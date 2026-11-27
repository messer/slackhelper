//! JSON output shapes. Empty/false fields are omitted to save tokens.

use serde::Serialize;

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize)]
pub struct Report {
    pub window: WindowOut,
    pub me: Me,
    pub attention: Vec<Attention>,
    pub channels: Vec<ChannelOut>,
    pub quiet_channels: Vec<String>,
    pub stats: Stats,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct WindowOut {
    pub start: String,
    pub end: String,
    pub start_ts: String,
    pub end_ts: String,
    pub hours: f64,
    pub tz: String,
}

#[derive(Serialize)]
pub struct Me {
    pub id: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct Attention {
    pub channel: String,
    pub ts: String,
    pub from: String,
    /// "mention" or "reply_in_my_thread"
    pub reason: &'static str,
    pub permalink: String,
}

#[derive(Serialize)]
pub struct ChannelOut {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "is_false")]
    pub private: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub ext_shared: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub ops_channel: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<MessageOut>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ops_summaries: Vec<OpsSummary>,
}

#[derive(Serialize, Clone)]
pub struct MessageOut {
    pub ts: String,
    pub time: String,
    pub user: String,
    #[serde(skip_serializing_if = "is_false")]
    pub bot: bool,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub mentions_me: bool,
    pub permalink: String,
    /// Total replies in the thread (including any outside the window).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_count: Option<u32>,
    /// Parent posted before the window; included only as context for in-window replies.
    #[serde(skip_serializing_if = "is_false")]
    pub parent_outside_window: bool,
    /// Replies posted inside the window.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<MessageOut>,
}

#[derive(Serialize, Debug)]
pub struct OpsSummary {
    pub bot: String,
    pub count: usize,
    pub failures: usize,
    pub first: String,
    pub last: String,
    pub last_ts: String,
    pub flap_transitions: usize,
    /// State of the most recent classifiable message: failure | success | unknown.
    pub last_state: String,
    pub samples: Vec<String>,
}

#[derive(Serialize, Default)]
pub struct Stats {
    pub channels_total: usize,
    pub channels_active: usize,
    pub messages_total: usize,
    pub messages_collapsed: usize,
    pub threads_fetched: usize,
    pub old_threads_with_new_replies: usize,
}
