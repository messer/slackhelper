//! Turn Slack message payloads into plain text.

use crate::slack::RawMessage;
use crate::users::Users;
use serde_json::Value;

/// Raw message text with Slack markup intact (`<@U..>`, `<url|label>`).
/// Bot posts often carry their content only in attachments or blocks, so those are
/// flattened too. Link unfurls are skipped to keep output small.
pub fn raw_text(m: &RawMessage) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(t) = &m.text {
        push_unique(&mut lines, t);
    }
    for a in &m.attachments {
        if a.get("from_url").is_some() || a["is_msg_unfurl"].as_bool() == Some(true) {
            continue;
        }
        let mut any = false;
        for key in ["pretext", "author_name", "title", "text"] {
            if let Some(s) = a[key].as_str() {
                any |= !s.trim().is_empty();
                push_unique(&mut lines, s);
            }
        }
        for f in a["fields"].as_array().into_iter().flatten() {
            let title = f["title"].as_str().unwrap_or("").trim();
            let value = f["value"].as_str().unwrap_or("").trim();
            if !value.is_empty() {
                any = true;
                push_unique(
                    &mut lines,
                    &if title.is_empty() {
                        value.to_string()
                    } else {
                        format!("{title}: {value}")
                    },
                );
            }
        }
        if !any {
            if let Some(s) = a["fallback"].as_str() {
                push_unique(&mut lines, s);
            }
        }
    }
    if lines.is_empty() {
        let mut block_lines = Vec::new();
        for b in &m.blocks {
            flatten_block(b, &mut block_lines);
        }
        for l in &block_lines {
            push_unique(&mut lines, l);
        }
    }
    lines.join("\n")
}

fn push_unique(lines: &mut Vec<String>, s: &str) {
    let s = s.trim();
    if !s.is_empty() && !lines.iter().any(|l| l == s) {
        lines.push(s.to_string());
    }
}

fn flatten_block(b: &Value, out: &mut Vec<String>) {
    let mut push = |v: &Value| {
        if let Some(s) = v.as_str() {
            out.push(s.to_string());
        }
    };
    match b["type"].as_str().unwrap_or("") {
        "section" => {
            push(&b["text"]["text"]);
            for f in b["fields"].as_array().into_iter().flatten() {
                push(&f["text"]);
            }
        }
        "header" => push(&b["text"]["text"]),
        "context" => {
            for e in b["elements"].as_array().into_iter().flatten() {
                push(&e["text"]);
            }
        }
        "rich_text" => {
            let mut s = String::new();
            rich_elements(&b["elements"], &mut s);
            out.push(s);
        }
        _ => {}
    }
}

/// Rich text elements, re-encoded as Slack markup so `render` handles them uniformly.
fn rich_elements(v: &Value, s: &mut String) {
    for e in v.as_array().into_iter().flatten() {
        let str_of = |k: &str| e[k].as_str().unwrap_or("").to_string();
        match e["type"].as_str().unwrap_or("") {
            "text" => s.push_str(&escape(&str_of("text"))),
            "link" => {
                let url = str_of("url");
                match e["text"].as_str() {
                    Some(t) if !t.is_empty() => s.push_str(&format!("<{url}|{}>", escape(t))),
                    _ => s.push_str(&format!("<{url}>")),
                }
            }
            "user" => s.push_str(&format!("<@{}>", str_of("user_id"))),
            "channel" => s.push_str(&format!("<#{}>", str_of("channel_id"))),
            "usergroup" => s.push_str(&format!("<!subteam^{}>", str_of("usergroup_id"))),
            "broadcast" => s.push_str(&format!("<!{}>", str_of("range"))),
            "emoji" => s.push_str(&format!(":{}:", str_of("name"))),
            "rich_text_section" | "rich_text_quote" | "rich_text_preformatted" => {
                rich_elements(&e["elements"], s);
                s.push('\n');
            }
            "rich_text_list" => {
                for item in e["elements"].as_array().into_iter().flatten() {
                    s.push_str("- ");
                    rich_elements(&item["elements"], s);
                    s.push('\n');
                }
            }
            _ => {}
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// True if the raw text @-mentions `user_id`.
pub fn mentions(raw: &str, user_id: &str) -> bool {
    raw.contains(&format!("<@{user_id}>")) || raw.contains(&format!("<@{user_id}|"))
}

/// Replace Slack markup with readable text: `<@U1>` -> `@Name`, `<url|label>` -> `label (url)`.
pub fn render(raw: &str, users: &Users) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('>') {
            Some(j) => {
                out.push_str(&render_token(&after[..j], users));
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    unescape(&out)
}

fn render_token(inner: &str, users: &Users) -> String {
    let (target, label) = match inner.split_once('|') {
        Some((t, l)) => (t, Some(l)),
        None => (inner, None),
    };
    if let Some(id) = target.strip_prefix('@') {
        return format!("@{}", users.name(id));
    }
    if let Some(id) = target.strip_prefix('#') {
        return format!("#{}", label.unwrap_or(id));
    }
    if let Some(special) = target.strip_prefix('!') {
        if let Some(l) = label {
            return l.to_string();
        }
        let name = special.split('^').next().unwrap_or(special);
        return format!("@{name}");
    }
    match label {
        Some(l) if l != target => format!("{l} ({target})"),
        _ => target.to_string(),
    }
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max_chars).collect();
    t.push('…');
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn users() -> Users {
        Users::from_map(HashMap::from([("U1".to_string(), "Alice".to_string())]))
    }

    fn msg(v: Value) -> RawMessage {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn renders_markup() {
        let s = "hi <@U1> and <@U9|x> see <https://a.b|docs> <https://c.d> in <#C1|general> <!here> &amp; <!subteam^S1|@eng>";
        assert_eq!(
            render(s, &users()),
            "hi @Alice and @U9 see docs (https://a.b) https://c.d in #general @here & @eng"
        );
    }

    #[test]
    fn mention_detection() {
        assert!(mentions("ping <@U1>", "U1"));
        assert!(mentions("ping <@U1|nate>", "U1"));
        assert!(!mentions("ping <@U12>", "U1"));
    }

    #[test]
    fn bot_attachments_are_flattened() {
        let m = msg(json!({
            "ts": "1.0", "bot_id": "B1", "text": "",
            "attachments": [{
                "color": "danger",
                "title": "Pipeline #42 failed",
                "text": "e2e: 3 specs failed",
                "fields": [{"title": "Branch", "value": "main"}],
                "fallback": "ignored"
            }]
        }));
        assert_eq!(
            raw_text(&m),
            "Pipeline #42 failed\ne2e: 3 specs failed\nBranch: main"
        );
    }

    #[test]
    fn unfurls_skipped_and_fallback_used() {
        let m = msg(json!({
            "ts": "1.0", "text": "look",
            "attachments": [
                {"from_url": "https://x", "title": "Preview", "text": "long preview"},
                {"fallback": "only fallback"}
            ]
        }));
        assert_eq!(raw_text(&m), "look\nonly fallback");
    }

    #[test]
    fn blocks_used_when_no_text() {
        let m = msg(json!({
            "ts": "1.0",
            "blocks": [
                {"type": "header", "text": {"type": "plain_text", "text": "Deploy"}},
                {"type": "rich_text", "elements": [{"type": "rich_text_section", "elements": [
                    {"type": "text", "text": "hey "},
                    {"type": "user", "user_id": "U1"},
                    {"type": "link", "url": "https://x", "text": "run"}
                ]}]}
            ]
        }));
        let raw = raw_text(&m);
        assert!(mentions(&raw, "U1"));
        assert_eq!(render(&raw, &users()), "Deploy\nhey @Alicerun (https://x)");
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate("abcdef", 3), "abc…");
        assert_eq!(truncate("abc", 3), "abc");
    }
}
