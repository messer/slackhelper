//! User ID -> display name resolution with a 24h on-disk cache.

use crate::slack::Slack;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

const MAX_AGE_SECS: i64 = 24 * 3600;

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    fetched_at: i64,
    names: HashMap<String, String>,
}

#[derive(Default)]
pub struct Users {
    names: HashMap<String, String>,
}

impl Users {
    pub async fn load(client: &Slack, refresh: bool) -> Result<Self> {
        let now = chrono::Utc::now().timestamp();
        let path = cache_path();
        if !refresh {
            if let Some(cache) = path.as_ref().and_then(read_cache) {
                if now - cache.fetched_at < MAX_AGE_SECS {
                    return Ok(Self { names: cache.names });
                }
            }
        }
        let members = client
            .paginate("users.list", &[("limit", "200".into())], "members")
            .await?;
        let names: HashMap<String, String> = members.iter().filter_map(member_name).collect();
        if let Some(path) = path {
            let cache = Cache {
                fetched_at: now,
                names: names.clone(),
            };
            if let Err(e) = write_cache(&path, &cache) {
                eprintln!(
                    "warning: could not write user cache {}: {e}",
                    path.display()
                );
            }
        }
        Ok(Self { names })
    }

    pub fn name(&self, id: &str) -> String {
        self.names
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    #[cfg(test)]
    pub fn from_map(names: HashMap<String, String>) -> Self {
        Self { names }
    }
}

fn member_name(m: &Value) -> Option<(String, String)> {
    let id = m["id"].as_str()?.to_string();
    let pick = |v: &Value| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
    };
    let name = pick(&m["profile"]["display_name"])
        .or_else(|| pick(&m["profile"]["real_name"]))
        .or_else(|| pick(&m["real_name"]))
        .or_else(|| pick(&m["name"]))
        .unwrap_or_else(|| id.clone());
    Some((id, name))
}

fn cache_path() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("slackhelper").join("users.json"))
}

fn read_cache(path: &PathBuf) -> Option<Cache> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write_cache(path: &PathBuf, cache: &Cache) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_vec(cache)?)?;
    Ok(())
}
