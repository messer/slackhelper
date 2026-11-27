//! Orchestrates the read-only fetch and builds the report.

use crate::config::{Config, NoiseConfig};
use crate::extract::{mentions, raw_text, render, truncate};
use crate::noise::{
    classify, has_keyword, is_ops_channel, summarize, Collapsed, REPEAT_BOT_THRESHOLD,
};
use crate::output::{Attention, ChannelOut, Me, MessageOut, Report, Stats, WindowOut};
use crate::slack::{RawMessage, Slack};
use crate::users::Users;
use crate::window::{display_time, ts_micros, Window};
use anyhow::{Context, Result};
use futures::stream::{self, StreamExt};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const HUMAN_CHARS: usize = 4000;
const BOT_CHARS: usize = 600;
const OLD_PARENT_CHARS: usize = 300;
const SEARCH_PAGE_SIZE: usize = 100;
const SEARCH_MAX_PAGES: u64 = 100;

type ThreadKey = (String, String); // (channel_id, thread_ts)

struct Channel {
    id: String,
    name: String,
    private: bool,
    ext_shared: bool,
    purpose: String,
}

impl Channel {
    fn from_value(v: &Value) -> Option<Self> {
        let id = v["id"].as_str()?.to_string();
        Some(Self {
            name: v["name"].as_str().unwrap_or(&id).to_string(),
            private: v["is_private"].as_bool().unwrap_or(false),
            ext_shared: v["is_ext_shared"].as_bool().unwrap_or(false),
            purpose: v["purpose"]["value"].as_str().unwrap_or("").to_string(),
            id,
        })
    }
}

pub async fn run(
    client: &Slack,
    cfg: &Config,
    win: &Window,
    refresh_users: bool,
) -> Result<Report> {
    let mut warnings = Vec::new();

    let auth = client.call("auth.test", &[]).await?;
    let me = auth["user_id"]
        .as_str()
        .context("auth.test returned no user_id")?
        .to_string();
    let base_url = match &cfg.workspace_domain {
        Some(d) => format!("https://{d}.slack.com"),
        None => auth["url"]
            .as_str()
            .unwrap_or("https://slack.com")
            .trim_end_matches('/')
            .to_string(),
    };
    let users = Users::load(client, refresh_users).await?;

    let channels: Vec<Channel> = client
        .paginate(
            "users.conversations",
            &[
                ("types", "public_channel,private_channel".into()),
                ("exclude_archived", "true".into()),
                ("limit", "200".into()),
            ],
            "channels",
        )
        .await?
        .iter()
        .filter_map(Channel::from_value)
        .collect();
    let member_ids: HashSet<&str> = channels.iter().map(|c| c.id.as_str()).collect();

    // 1. Channel histories, in parallel.
    let (oldest, latest) = (win.start_ts(), win.end_ts());
    let histories: Vec<_> = stream::iter(&channels)
        .map(|ch| {
            let (oldest, latest) = (&oldest, &latest);
            async move { (ch, client.history(&ch.id, oldest, latest).await) }
        })
        .buffer_unordered(cfg.concurrency)
        .collect()
        .await;

    let mut tops: HashMap<String, Vec<RawMessage>> = HashMap::new();
    let mut parent_threads: BTreeSet<ThreadKey> = BTreeSet::new();
    let mut old_threads: BTreeSet<ThreadKey> = BTreeSet::new();
    for (ch, res) in histories {
        let msgs = match res {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("#{}: {e:#}", ch.name));
                continue;
            }
        };
        for m in msgs {
            if m.is_housekeeping() || !win.contains(&m.ts) {
                continue;
            }
            if m.is_reply() {
                // "Also send to channel" reply. Its thread is handled via the parent.
                let tt = m.thread_ts.clone().unwrap_or_default();
                if ts_micros(&tt).is_some_and(|t| t < win.start_micros()) {
                    old_threads.insert((ch.id.clone(), tt));
                }
                continue;
            }
            if m.reply_count.unwrap_or(0) > 0 {
                parent_threads.insert((ch.id.clone(), m.ts.clone()));
            }
            tops.entry(ch.id.clone()).or_default().push(m);
        }
    }

    // 2. Search sweep: in-window replies to threads whose parent predates the window.
    match search_old_threads(client, win, &member_ids).await {
        Ok((found, truncated)) => {
            old_threads.extend(found);
            if truncated {
                warnings.push(format!(
                    "search.messages hit its {SEARCH_MAX_PAGES}-page cap before reaching the window start; \
                     some replies to older threads may be missing (try a shorter window)"
                ));
            }
        }
        Err(e) => warnings.push(format!(
            "search.messages failed; replies to threads started before the window may be missing: {e:#}"
        )),
    }
    old_threads.retain(|k| !parent_threads.contains(k));

    // 3. Thread replies, in parallel.
    let fetched: Vec<_> = stream::iter(parent_threads.iter().chain(old_threads.iter()))
        .map(|k| async move { (k, client.replies(&k.0, &k.1).await) })
        .buffer_unordered(cfg.concurrency)
        .collect()
        .await;
    let mut threads: HashMap<ThreadKey, Vec<RawMessage>> = HashMap::new();
    for (k, res) in fetched {
        match res {
            Ok(msgs) => {
                threads.insert(k.clone(), msgs);
            }
            Err(e) => warnings.push(format!("thread {} in {}: {e:#}", k.1, k.0)),
        }
    }

    // 4. Build per-channel output.
    let ctx = Ctx {
        users: &users,
        me: &me,
        base_url: &base_url,
        win,
    };
    let mut stats = Stats {
        channels_total: channels.len(),
        threads_fetched: threads.len(),
        ..Default::default()
    };
    let mut out_channels = Vec::new();
    let mut quiet = Vec::new();
    let mut attention = Vec::new();

    for ch in &channels {
        let msgs = tops.remove(&ch.id).unwrap_or_default();
        let old: Vec<&str> = old_threads
            .iter()
            .filter(|(c, _)| *c == ch.id)
            .map(|(_, tt)| tt.as_str())
            .collect();
        match ctx.build_channel(
            ch,
            msgs,
            &threads,
            &old,
            &cfg.noise,
            &mut stats,
            &mut attention,
        ) {
            Some(c) => {
                stats.channels_active += 1;
                out_channels.push(c);
            }
            None => quiet.push(ch.name.clone()),
        }
    }

    out_channels.sort_by(|a, b| a.name.cmp(&b.name));
    quiet.sort();
    attention.sort_by_key(|a| ts_micros(&a.ts));

    let fmt = "%Y-%m-%dT%H:%M%:z";
    Ok(Report {
        window: WindowOut {
            start: win.start.format(fmt).to_string(),
            end: win.end.format(fmt).to_string(),
            start_ts: oldest,
            end_ts: latest,
            hours: win.hours(),
            tz: win.tz().name().to_string(),
        },
        me: Me {
            name: users.name(&me),
            id: me,
        },
        attention,
        channels: out_channels,
        quiet_channels: quiet,
        stats,
        warnings,
    })
}

/// Replies (excluding the parent and housekeeping events) of a fetched thread.
fn thread_replies<'a>(thread: Option<&'a Vec<RawMessage>>, parent_ts: &str) -> Vec<&'a RawMessage> {
    thread
        .map(|t| {
            t.iter()
                .filter(|r| r.ts != parent_ts && !r.is_housekeeping())
                .collect()
        })
        .unwrap_or_default()
}

struct Ctx<'a> {
    users: &'a Users,
    me: &'a str,
    base_url: &'a str,
    win: &'a Window,
}

impl Ctx<'_> {
    fn author(&self, m: &RawMessage) -> String {
        if m.is_bot() {
            if let Some(n) = m.bot_profile.as_ref().and_then(|b| b.name.clone()) {
                return n;
            }
            if let Some(n) = &m.username {
                return n.clone();
            }
        }
        match (&m.user, &m.bot_id) {
            (Some(u), _) => self.users.name(u),
            (None, Some(b)) => b.clone(),
            (None, None) => "unknown".into(),
        }
    }

    fn permalink(&self, cid: &str, ts: &str, thread_ts: Option<&str>) -> String {
        permalink(self.base_url, cid, ts, thread_ts)
    }

    fn message(&self, cid: &str, m: &RawMessage, thread_ts: Option<&str>) -> MessageOut {
        let raw = raw_text(m);
        let bot = m.is_bot();
        let limit = if bot { BOT_CHARS } else { HUMAN_CHARS };
        MessageOut {
            ts: m.ts.clone(),
            time: display_time(&m.ts, self.win.tz()),
            user: self.author(m),
            bot,
            text: truncate(&render(&raw, self.users), limit),
            files: m
                .files
                .iter()
                .filter_map(|f| f.name.clone().or_else(|| f.title.clone()))
                .collect(),
            mentions_me: mentions(&raw, self.me),
            permalink: self.permalink(cid, &m.ts, thread_ts),
            reply_count: if thread_ts.is_none() {
                m.reply_count.filter(|c| *c > 0)
            } else {
                None
            },
            parent_outside_window: false,
            replies: Vec::new(),
        }
    }

    /// Parent message plus its in-window replies.
    fn thread_out(
        &self,
        cid: &str,
        parent: &RawMessage,
        replies: &[&RawMessage],
        parent_outside: bool,
    ) -> MessageOut {
        let mut out = self.message(cid, parent, None);
        if parent_outside {
            out.parent_outside_window = true;
            out.text = truncate(&out.text, OLD_PARENT_CHARS);
        }
        out.replies = replies
            .iter()
            .filter(|r| self.win.contains(&r.ts))
            .map(|r| self.message(cid, r, Some(&parent.ts)))
            .collect();
        out
    }

    /// Classify, collapse and assemble one channel. Returns None if nothing happened.
    #[allow(clippy::too_many_arguments)]
    fn build_channel(
        &self,
        ch: &Channel,
        mut msgs: Vec<RawMessage>,
        threads: &HashMap<ThreadKey, Vec<RawMessage>>,
        old_threads: &[&str],
        noise: &NoiseConfig,
        stats: &mut Stats,
        attention: &mut Vec<Attention>,
    ) -> Option<ChannelOut> {
        let ops_channel = is_ops_channel(&ch.name, &ch.purpose, &noise.channel_patterns);
        msgs.sort_by_key(|m| ts_micros(&m.ts));

        let mut bot_counts: HashMap<String, usize> = HashMap::new();
        for m in msgs.iter().filter(|m| m.is_bot()) {
            *bot_counts.entry(self.author(m)).or_default() += 1;
        }

        let mut kept: Vec<MessageOut> = Vec::new();
        let mut collapsed: BTreeMap<String, Vec<Collapsed>> = BTreeMap::new();

        for m in &msgs {
            let replies = thread_replies(threads.get(&(ch.id.clone(), m.ts.clone())), &m.ts);
            let out = self.thread_out(&ch.id, m, &replies, false);
            stats.messages_total += 1 + out.replies.len();

            let kw = &noise.escalation_keywords;
            let human_reply = replies.iter().any(|r| !r.is_bot());
            let escalated =
                has_keyword(&out.text, kw) || out.replies.iter().any(|r| has_keyword(&r.text, kw));
            let repetitive = ops_channel
                || bot_counts.get(&out.user).copied().unwrap_or(0) >= REPEAT_BOT_THRESHOLD;

            if m.is_bot() && !out.mentions_me && !human_reply && !escalated && repetitive {
                stats.messages_collapsed += 1 + out.replies.len();
                collapsed
                    .entry(out.user.clone())
                    .or_default()
                    .push(Collapsed {
                        state: classify(m, &out.text),
                        ts: out.ts,
                        time: out.time,
                        text: out.text,
                    });
            } else {
                self.attention(&ch.name, m, &out, &replies, false, attention);
                kept.push(out);
            }
        }

        for tt in old_threads {
            let Some(thread) = threads.get(&(ch.id.clone(), tt.to_string())) else {
                continue;
            };
            let Some(parent) = thread.iter().find(|r| r.ts == *tt) else {
                continue;
            };
            let replies = thread_replies(Some(thread), tt);
            let out = self.thread_out(&ch.id, parent, &replies, true);
            if out.replies.is_empty() {
                continue;
            }
            stats.messages_total += out.replies.len();
            stats.old_threads_with_new_replies += 1;
            self.attention(&ch.name, parent, &out, &replies, true, attention);
            kept.push(out);
        }
        kept.sort_by_key(|m| ts_micros(&m.ts));

        let ops_summaries: Vec<_> = collapsed
            .iter()
            .map(|(bot, list)| summarize(bot, list))
            .collect();
        if kept.is_empty() && ops_summaries.is_empty() {
            return None;
        }
        Some(ChannelOut {
            id: ch.id.clone(),
            name: ch.name.clone(),
            private: ch.private,
            ext_shared: ch.ext_shared,
            ops_channel,
            messages: kept,
            ops_summaries,
        })
    }

    fn attention(
        &self,
        channel: &str,
        parent: &RawMessage,
        out: &MessageOut,
        replies: &[&RawMessage],
        parent_outside: bool,
        acc: &mut Vec<Attention>,
    ) {
        let is_me = |m: &RawMessage| m.user.as_deref() == Some(self.me);
        if !parent_outside && out.mentions_me && !is_me(parent) {
            acc.push(Attention {
                channel: channel.to_string(),
                ts: out.ts.clone(),
                from: out.user.clone(),
                reason: "mention",
                permalink: out.permalink.clone(),
            });
        }
        let my_thread = is_me(parent) || replies.iter().any(|r| is_me(r));
        let in_window = replies.iter().filter(|r| self.win.contains(&r.ts));
        for (raw, r) in in_window.zip(&out.replies) {
            if is_me(raw) {
                continue;
            }
            let reason = if r.mentions_me {
                "mention"
            } else if my_thread {
                "reply_in_my_thread"
            } else {
                continue;
            };
            acc.push(Attention {
                channel: channel.to_string(),
                ts: r.ts.clone(),
                from: r.user.clone(),
                reason,
                permalink: r.permalink.clone(),
            });
        }
    }
}

pub fn permalink(base_url: &str, cid: &str, ts: &str, thread_ts: Option<&str>) -> String {
    let mut s = format!("{base_url}/archives/{cid}/p{}", ts.replace('.', ""));
    if let Some(tt) = thread_ts {
        s.push_str(&format!("?thread_ts={tt}&cid={cid}"));
    }
    s
}

async fn search_old_threads(
    client: &Slack,
    win: &Window,
    members: &HashSet<&str>,
) -> Result<(BTreeSet<ThreadKey>, bool)> {
    let query = format!("after:{}", win.search_after_date());
    let mut found = BTreeSet::new();
    let mut page: u64 = 1;
    loop {
        let body = client
            .call(
                "search.messages",
                &[
                    ("query", query.clone()),
                    ("count", SEARCH_PAGE_SIZE.to_string()),
                    ("page", page.to_string()),
                    ("sort", "timestamp".into()),
                    ("sort_dir", "desc".into()),
                ],
            )
            .await?;
        let matches = body["messages"]["matches"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let (threads, reached_older) = old_threads_from_matches(&matches, win, members);
        found.extend(threads);
        let pages = body["messages"]["paging"]["pages"].as_u64().unwrap_or(1);
        if matches.is_empty() || reached_older || page >= pages {
            return Ok((found, false));
        }
        if page >= SEARCH_MAX_PAGES {
            return Ok((found, true));
        }
        page += 1;
    }
}

/// From search matches (sorted newest first), collect (channel, thread_ts) for in-window
/// replies in member channels whose parent predates the window. The flag reports whether
/// any match was older than the window, meaning later pages are unnecessary.
fn old_threads_from_matches(
    matches: &[Value],
    win: &Window,
    members: &HashSet<&str>,
) -> (BTreeSet<ThreadKey>, bool) {
    let mut out = BTreeSet::new();
    let mut reached_older = false;
    for m in matches {
        let ts = m["ts"].as_str().unwrap_or("");
        let Some(t) = ts_micros(ts) else { continue };
        if t < win.start_micros() {
            reached_older = true;
            continue;
        }
        if t > win.end_micros() {
            continue;
        }
        let cid = m["channel"]["id"].as_str().unwrap_or("");
        if !members.contains(cid) {
            continue; // DMs, group DMs, non-member public channels
        }
        let Some(tt) = m["permalink"].as_str().and_then(thread_ts_from_permalink) else {
            continue;
        };
        if tt != ts && ts_micros(&tt).is_some_and(|p| p < win.start_micros()) {
            out.insert((cid.to_string(), tt));
        }
    }
    (out, reached_older)
}

fn thread_ts_from_permalink(p: &str) -> Option<String> {
    let (_, rest) = p.split_once("thread_ts=")?;
    let tt = rest.split('&').next()?;
    (!tt.is_empty()).then(|| tt.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::America::New_York;
    use serde_json::json;

    fn win() -> Window {
        // 1700698278 .. 1700784678
        Window::compute(
            New_York.timestamp_opt(1_700_784_678, 0).unwrap(),
            Some(24),
            None,
        )
        .unwrap()
    }

    #[test]
    fn permalinks() {
        assert_eq!(
            permalink("https://acme.slack.com", "C1", "1700700000.000100", None),
            "https://acme.slack.com/archives/C1/p1700700000000100"
        );
        assert_eq!(
            permalink("https://acme.slack.com", "C1", "1700700000.000200", Some("1700600000.000100")),
            "https://acme.slack.com/archives/C1/p1700700000000200?thread_ts=1700600000.000100&cid=C1"
        );
    }

    #[test]
    fn thread_ts_parsing() {
        assert_eq!(
            thread_ts_from_permalink("https://x/archives/C1/p1?thread_ts=1700600000.000100&cid=C1")
                .as_deref(),
            Some("1700600000.000100")
        );
        assert_eq!(thread_ts_from_permalink("https://x/archives/C1/p1"), None);
    }

    #[test]
    fn search_match_filtering() {
        let members: HashSet<&str> = ["C1", "C2"].into_iter().collect();
        let mk = |cid: &str, ts: &str, tt: Option<&str>| {
            let link = match tt {
                Some(t) => format!("https://x/archives/{cid}/p?thread_ts={t}&cid={cid}"),
                None => format!("https://x/archives/{cid}/p"),
            };
            json!({"ts": ts, "channel": {"id": cid}, "permalink": link})
        };
        let matches = vec![
            mk("C1", "1700780000.000001", Some("1700600000.000001")), // reply to old parent: keep
            mk("C1", "1700779000.000001", Some("1700600000.000001")), // same thread: dedupe
            mk("C2", "1700770000.000001", Some("1700750000.000001")), // parent in window: skip
            mk("D1", "1700760000.000001", Some("1700600000.000009")), // DM: skip
            mk("C2", "1700750000.000001", None),                      // top-level: skip
            mk("C2", "1700740000.000001", Some("1700740000.000001")), // parent itself: skip
            mk("C2", "1700600000.000002", Some("1700500000.000001")), // before window
        ];
        let (found, reached_older) = old_threads_from_matches(&matches, &win(), &members);
        assert!(reached_older);
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            vec![("C1".to_string(), "1700600000.000001".to_string())]
        );
    }

    fn ctx_parts() -> (Users, Window) {
        let users = Users::from_map(HashMap::from([
            ("UME".to_string(), "Me".to_string()),
            ("U2".to_string(), "Alice".to_string()),
        ]));
        (users, win())
    }

    fn chan(id: &str, name: &str) -> Channel {
        Channel {
            id: id.into(),
            name: name.into(),
            private: false,
            ext_shared: false,
            purpose: String::new(),
        }
    }

    fn raw(v: Value) -> RawMessage {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn devops_ci_posts_collapse_but_escalations_survive() {
        let (users, win) = ctx_parts();
        let ctx = Ctx {
            users: &users,
            me: "UME",
            base_url: "https://acme.slack.com",
            win: &win,
        };
        let mut msgs: Vec<RawMessage> = (0..80)
            .map(|i| {
                let state = if i % 2 == 0 { "passed" } else { "failed" };
                raw(json!({
                    "ts": format!("{}.000000", 1_700_700_000 + i * 60),
                    "bot_id": "B1", "bot_profile": {"name": "CIBot"},
                    "text": "", "attachments": [{"title": format!("E2E pipeline {state}")}]
                }))
            })
            .collect();
        // Bot alert with a human reply discussing a rollback: kept.
        msgs.push(raw(json!({
            "ts": "1700760000.000000", "bot_id": "B1", "bot_profile": {"name": "CIBot"},
            "text": "Deploy failed", "reply_count": 1, "thread_ts": "1700760000.000000"
        })));
        // Human message mentioning me: kept + attention.
        msgs.push(raw(
            json!({"ts": "1700761000.000000", "user": "U2", "text": "<@UME> can you look?"}),
        ));

        let threads = HashMap::from([
            (
                ("C1".to_string(), "1700760000.000000".to_string()),
                vec![
                    raw(
                        json!({"ts": "1700760000.000000", "bot_id": "B1", "text": "Deploy failed", "thread_ts": "1700760000.000000"}),
                    ),
                    raw(
                        json!({"ts": "1700760100.000000", "user": "U2", "text": "rolling back", "thread_ts": "1700760000.000000"}),
                    ),
                ],
            ),
            (
                ("C1".to_string(), "1700600000.000000".to_string()),
                vec![
                    raw(
                        json!({"ts": "1700600000.000000", "user": "UME", "text": "old question", "thread_ts": "1700600000.000000", "reply_count": 2}),
                    ),
                    raw(
                        json!({"ts": "1700600500.000000", "user": "U2", "text": "old answer", "thread_ts": "1700600000.000000"}),
                    ),
                    raw(
                        json!({"ts": "1700770000.000000", "user": "U2", "text": "new answer", "thread_ts": "1700600000.000000"}),
                    ),
                ],
            ),
        ]);

        let mut stats = Stats::default();
        let mut attention = Vec::new();
        let out = ctx
            .build_channel(
                &chan("C1", "devops"),
                msgs,
                &threads,
                &["1700600000.000000"],
                &NoiseConfig::default(),
                &mut stats,
                &mut attention,
            )
            .expect("active");

        assert!(out.ops_channel);
        assert_eq!(out.ops_summaries.len(), 1);
        let s = &out.ops_summaries[0];
        assert_eq!((s.bot.as_str(), s.count, s.failures), ("CIBot", 80, 40));
        assert_eq!(s.flap_transitions, 79);
        assert_eq!(s.last_state, "failure");

        let texts: Vec<&str> = out.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["old question", "Deploy failed", "@Me can you look?"]
        );
        let old = &out.messages[0];
        assert!(old.parent_outside_window);
        assert_eq!(old.replies.len(), 1);
        assert_eq!(old.replies[0].text, "new answer");
        assert_eq!(out.messages[1].replies[0].text, "rolling back");

        assert_eq!(stats.messages_total, 80 + 2 + 1 + 1);
        assert_eq!(stats.messages_collapsed, 80);
        assert_eq!(stats.old_threads_with_new_replies, 1);

        let reasons: Vec<(&str, &str)> = attention
            .iter()
            .map(|a| (a.ts.as_str(), a.reason))
            .collect();
        assert_eq!(
            reasons,
            vec![
                ("1700761000.000000", "mention"),
                ("1700770000.000000", "reply_in_my_thread")
            ]
        );
    }

    #[test]
    fn occasional_bot_in_normal_channel_is_kept() {
        let (users, win) = ctx_parts();
        let ctx = Ctx {
            users: &users,
            me: "UME",
            base_url: "https://acme.slack.com",
            win: &win,
        };
        let msgs = vec![raw(
            json!({"ts": "1700700000.000000", "bot_id": "B9", "username": "Jira", "text": "Ticket assigned"}),
        )];
        let mut stats = Stats::default();
        let out = ctx
            .build_channel(
                &chan("C2", "general"),
                msgs,
                &HashMap::new(),
                &[],
                &NoiseConfig::default(),
                &mut stats,
                &mut Vec::new(),
            )
            .unwrap();
        assert_eq!(out.messages.len(), 1);
        assert!(out.ops_summaries.is_empty());
        assert!(ctx
            .build_channel(
                &chan("C3", "quiet"),
                vec![],
                &HashMap::new(),
                &[],
                &NoiseConfig::default(),
                &mut stats,
                &mut Vec::new()
            )
            .is_none());
    }
}
