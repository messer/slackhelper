//! Thin read-only Slack Web API client.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

const API: &str = "https://slack.com/api";
const MAX_ATTEMPTS: u32 = 6;

pub struct Slack {
    http: reqwest::Client,
    token: String,
}

impl Slack {
    pub fn new(token: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("slackhelper/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http, token })
    }

    /// Call a Web API method with GET, retrying on HTTP 429 per Retry-After.
    pub async fn call(&self, method: &str, params: &[(&'static str, String)]) -> Result<Value> {
        let url = format!("{API}/{method}");
        for _ in 0..MAX_ATTEMPTS {
            let resp = self
                .http
                .get(&url)
                .bearer_auth(&self.token)
                .query(params)
                .send()
                .await
                .with_context(|| format!("{method}: request failed"))?;
            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let wait = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(5);
                tokio::time::sleep(Duration::from_secs(wait.max(1))).await;
                continue;
            }
            let status = resp.status();
            let body: Value = resp
                .json()
                .await
                .with_context(|| format!("{method}: HTTP {status}, non-JSON body"))?;
            if body["ok"].as_bool() != Some(true) {
                let err = body["error"].as_str().unwrap_or("unknown_error");
                bail!("{method}: {err}");
            }
            return Ok(body);
        }
        bail!("{method}: still rate limited after {MAX_ATTEMPTS} attempts")
    }

    /// Follow `response_metadata.next_cursor` and concatenate the array at `key`.
    pub async fn paginate(
        &self,
        method: &str,
        params: &[(&'static str, String)],
        key: &str,
    ) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor = String::new();
        loop {
            let mut p = params.to_vec();
            if !cursor.is_empty() {
                p.push(("cursor", cursor.clone()));
            }
            let body = self.call(method, &p).await?;
            if let Some(items) = body[key].as_array() {
                out.extend(items.iter().cloned());
            }
            cursor = body["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or("")
                .to_string();
            if cursor.is_empty() {
                return Ok(out);
            }
        }
    }

    pub async fn history(
        &self,
        channel: &str,
        oldest: &str,
        latest: &str,
    ) -> Result<Vec<RawMessage>> {
        let items = self
            .paginate(
                "conversations.history",
                &[
                    ("channel", channel.to_string()),
                    ("oldest", oldest.to_string()),
                    ("latest", latest.to_string()),
                    ("inclusive", "true".into()),
                    ("limit", "200".into()),
                ],
                "messages",
            )
            .await?;
        Ok(parse_messages(items))
    }

    /// All messages in a thread, parent first.
    pub async fn replies(&self, channel: &str, thread_ts: &str) -> Result<Vec<RawMessage>> {
        let items = self
            .paginate(
                "conversations.replies",
                &[
                    ("channel", channel.to_string()),
                    ("ts", thread_ts.to_string()),
                    ("limit", "200".into()),
                ],
                "messages",
            )
            .await?;
        Ok(parse_messages(items))
    }
}

fn parse_messages(items: Vec<Value>) -> Vec<RawMessage> {
    items
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawMessage {
    #[serde(default)]
    pub ts: String,
    pub user: Option<String>,
    pub bot_id: Option<String>,
    pub username: Option<String>,
    pub bot_profile: Option<BotProfile>,
    pub subtype: Option<String>,
    pub text: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default)]
    pub blocks: Vec<Value>,
    #[serde(default)]
    pub files: Vec<FileRef>,
    pub thread_ts: Option<String>,
    pub reply_count: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BotProfile {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileRef {
    pub name: Option<String>,
    pub title: Option<String>,
}

impl RawMessage {
    pub fn is_bot(&self) -> bool {
        self.bot_id.is_some() || self.subtype.as_deref() == Some("bot_message")
    }

    /// Housekeeping events (joins, topic changes, ...) that carry no content.
    pub fn is_housekeeping(&self) -> bool {
        matches!(
            self.subtype.as_deref(),
            Some(
                "channel_join"
                    | "channel_leave"
                    | "channel_topic"
                    | "channel_purpose"
                    | "channel_name"
                    | "channel_archive"
                    | "channel_unarchive"
                    | "channel_convert_to_private"
                    | "channel_convert_to_public"
                    | "group_join"
                    | "group_leave"
                    | "group_topic"
                    | "group_purpose"
                    | "group_name"
                    | "pinned_item"
                    | "unpinned_item"
                    | "bot_add"
                    | "bot_remove"
            )
        )
    }

    /// True if this is a thread reply rather than a top-level message / thread parent.
    pub fn is_reply(&self) -> bool {
        matches!(&self.thread_ts, Some(t) if *t != self.ts)
    }
}
