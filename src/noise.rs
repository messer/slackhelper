//! Ops-noise classification and collapsing.

use crate::extract::truncate;
use crate::output::OpsSummary;
use crate::slack::RawMessage;
use std::collections::HashSet;

/// Bot messages in a non-ops channel are collapsed only if the same bot posted at
/// least this many times in the window (i.e. repetitive automation).
pub const REPEAT_BOT_THRESHOLD: usize = 3;

const SAMPLE_CHARS: usize = 200;

fn words(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// A pattern matches a whole `-`/`_`-separated token of the name or a word of the
/// purpose; patterns containing `-` match as substrings. Avoids "ci" matching "social".
pub fn is_ops_channel(name: &str, purpose: &str, patterns: &[String]) -> bool {
    let name = name.to_lowercase();
    let name_tokens: HashSet<&str> = name.split(['-', '_']).collect();
    let purpose_lower = purpose.to_lowercase();
    let purpose_words = words(purpose);
    patterns.iter().any(|p| {
        let p = p.to_lowercase();
        name_tokens.contains(p.as_str())
            || purpose_words.contains(&p)
            || (p.contains('-') && (name.contains(&p) || purpose_lower.contains(&p)))
    })
}

/// Whole-word (or simple plural) keyword match; keywords with spaces match as substrings.
pub fn has_keyword(text: &str, keywords: &[String]) -> bool {
    let lower = text.to_lowercase();
    let ws = words(text);
    keywords.iter().any(|k| {
        let k = k.to_lowercase();
        if k.contains(' ') {
            lower.contains(&k)
        } else {
            ws.contains(&k) || ws.contains(&format!("{k}s"))
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Failure,
    Success,
    Unknown,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            State::Failure => "failure",
            State::Success => "success",
            State::Unknown => "unknown",
        }
    }
}

const FAILURE_WORDS: &[&str] = &[
    "fail",
    "failed",
    "failing",
    "failure",
    "error",
    "errored",
    "errors",
    "firing",
    "critical",
    "down",
    "broken",
    "unhealthy",
    "timeout",
    "crashed",
    "alert",
    "alarm",
];
const SUCCESS_WORDS: &[&str] = &[
    "pass",
    "passed",
    "passing",
    "succeeded",
    "success",
    "successful",
    "resolved",
    "recovered",
    "ok",
    "green",
    "fixed",
    "healthy",
];
const FAILURE_EMOJI: &[&str] = &[
    ":x:",
    ":red_circle:",
    ":rotating_light:",
    ":fire:",
    ":warning:",
];
const SUCCESS_EMOJI: &[&str] = &[
    ":white_check_mark:",
    ":heavy_check_mark:",
    ":large_green_circle:",
];

/// Crude failure/success classification. Failure wins when both appear ("3 passed, 1 failed").
pub fn classify(m: &RawMessage, text: &str) -> State {
    let colors: Vec<&str> = m
        .attachments
        .iter()
        .filter_map(|a| a["color"].as_str())
        .collect();
    let lower = text.to_lowercase();
    let ws = words(text);
    let has = |list: &[&str]| list.iter().any(|w| ws.contains(*w));
    if colors.contains(&"danger")
        || has(FAILURE_WORDS)
        || FAILURE_EMOJI.iter().any(|e| lower.contains(e))
    {
        State::Failure
    } else if colors.contains(&"good")
        || has(SUCCESS_WORDS)
        || SUCCESS_EMOJI.iter().any(|e| lower.contains(e))
    {
        State::Success
    } else {
        State::Unknown
    }
}

pub struct Collapsed {
    pub ts: String,
    pub time: String,
    pub text: String,
    pub state: State,
}

/// Summarise one bot's collapsed messages (must be sorted by ts ascending, non-empty).
pub fn summarize(bot: &str, msgs: &[Collapsed]) -> OpsSummary {
    let known: Vec<State> = msgs
        .iter()
        .map(|m| m.state)
        .filter(|s| *s != State::Unknown)
        .collect();
    let flap_transitions = known.windows(2).filter(|w| w[0] != w[1]).count();
    let last_state = known.last().copied().unwrap_or(State::Unknown);

    let first = msgs.first().expect("non-empty");
    let last = msgs.last().expect("non-empty");
    let mut samples: Vec<String> = Vec::new();
    let last_failure = msgs.iter().rev().find(|m| m.state == State::Failure);
    for m in [Some(last), last_failure, Some(first)]
        .into_iter()
        .flatten()
    {
        let s = truncate(&m.text, SAMPLE_CHARS);
        if !s.is_empty() && !samples.contains(&s) {
            samples.push(s);
        }
    }
    let failures = msgs.iter().filter(|m| m.state == State::Failure).count();

    OpsSummary {
        bot: bot.to_string(),
        count: msgs.len(),
        failures,
        first: first.time.clone(),
        last: last.time.clone(),
        last_ts: last.ts.clone(),
        flap_transitions,
        last_state: last_state.label().to_string(),
        samples,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NoiseConfig;
    use serde_json::json;

    #[test]
    fn ops_channel_matching() {
        let p = NoiseConfig::default().channel_patterns;
        assert!(is_ops_channel("devops", "", &p));
        assert!(is_ops_channel("eng-ci", "", &p));
        assert!(is_ops_channel("prod_alerts", "", &p));
        assert!(is_ops_channel("random", "Notifications from CI", &p));
        let hyphenated = vec!["build-results".to_string()];
        assert!(is_ops_channel("x-build-results", "", &hyphenated));
        assert!(!is_ops_channel("build", "", &hyphenated));
        assert!(!is_ops_channel("social", "", &p));
        assert!(!is_ops_channel("support", "customer questions", &p));
    }

    #[test]
    fn keyword_matching() {
        let k = NoiseConfig::default().escalation_keywords;
        assert!(has_keyword("This hit customers in prod", &k));
        assert!(has_keyword("site is DOWN", &k));
        assert!(!has_keyword("download artifacts", &k));
        assert!(!has_keyword("Pipeline passed", &k));
    }

    fn m(color: Option<&str>) -> RawMessage {
        let a = match color {
            Some(c) => json!([{"color": c}]),
            None => json!([]),
        };
        serde_json::from_value(json!({"ts": "1.0", "attachments": a})).unwrap()
    }

    #[test]
    fn classification() {
        assert_eq!(classify(&m(None), "Pipeline failed"), State::Failure);
        assert_eq!(classify(&m(None), "3 passed, 1 failed"), State::Failure);
        assert_eq!(
            classify(&m(None), "Pipeline passed :white_check_mark:"),
            State::Success
        );
        assert_eq!(classify(&m(Some("danger")), "Pipeline #4"), State::Failure);
        assert_eq!(classify(&m(Some("good")), "Pipeline #4"), State::Success);
        assert_eq!(classify(&m(None), "Pipeline #4 started"), State::Unknown);
    }

    #[test]
    fn summary_counts_flaps() {
        let mk = |i: usize, s: State, t: &str| Collapsed {
            ts: format!("{i}.0"),
            time: format!("t{i}"),
            text: t.to_string(),
            state: s,
        };
        let msgs = vec![
            mk(1, State::Success, "ok 1"),
            mk(2, State::Failure, "fail 2"),
            mk(3, State::Unknown, "started"),
            mk(4, State::Success, "ok 4"),
            mk(5, State::Failure, "fail 5"),
        ];
        let s = summarize("CIBot", &msgs);
        assert_eq!(s.count, 5);
        assert_eq!(s.failures, 2);
        assert_eq!(s.flap_transitions, 3);
        assert_eq!(s.last_state, "failure");
        assert_eq!(s.first, "t1");
        assert_eq!(s.last, "t5");
        assert_eq!(s.samples, vec!["fail 5".to_string(), "ok 1".to_string()]);
    }
}
