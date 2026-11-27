use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
pub struct Config {
    pub token: String,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// Workspace subdomain used for permalinks. Defaults to the URL from auth.test.
    pub workspace_domain: Option<String>,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default)]
    pub noise: NoiseConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NoiseConfig {
    #[serde(default = "default_channel_patterns")]
    pub channel_patterns: Vec<String>,
    #[serde(default = "default_escalation_keywords")]
    pub escalation_keywords: Vec<String>,
}

impl Default for NoiseConfig {
    fn default() -> Self {
        Self {
            channel_patterns: default_channel_patterns(),
            escalation_keywords: default_escalation_keywords(),
        }
    }
}

fn default_timezone() -> String {
    "America/New_York".into()
}

fn default_concurrency() -> usize {
    8
}

fn default_channel_patterns() -> Vec<String> {
    ["sentry", "alerts", "ci", "devops"]
        .map(String::from)
        .to_vec()
}

fn default_escalation_keywords() -> Vec<String> {
    [
        "incident",
        "customer",
        "rollback",
        "postmortem",
        "outage",
        "down",
        "revert",
    ]
    .map(String::from)
    .to_vec()
}

pub fn default_path() -> Result<PathBuf> {
    Ok(dirs::config_dir()
        .context("cannot determine config directory")?
        .join("slackhelper")
        .join("config.toml"))
}

pub fn load(path: &Path) -> Result<Config> {
    check_permissions(path)?;
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading config {}", path.display()))?;
    let cfg: Config =
        toml::from_str(&raw).with_context(|| format!("parsing config {}", path.display()))?;
    if !cfg.token.starts_with("xoxp-") {
        bail!("config token must be a Slack user token (xoxp-...)");
    }
    if cfg.concurrency == 0 {
        bail!("concurrency must be at least 1");
    }
    Ok(cfg)
}

#[cfg(unix)]
fn check_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(path)
        .with_context(|| format!("config not found at {}", path.display()))?;
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        bail!(
            "config {} is readable by group/others (mode {:o}); run: chmod 600 {}",
            path.display(),
            mode & 0o777,
            path.display()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_permissions(_path: &Path) -> Result<()> {
    Ok(())
}
