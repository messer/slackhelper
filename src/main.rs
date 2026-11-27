mod config;
mod extract;
mod fetch;
mod noise;
mod output;
mod slack;
mod users;
mod window;

use anyhow::{anyhow, Result};
use chrono_tz::Tz;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

/// Read-only Slack fetcher that condenses recent channel activity into JSON for an LLM digest.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Config file path [default: ~/.config/slackhelper/config.toml]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Fetch activity in all member channels for the window and print JSON.
    /// Default window: last 24h, or 72h on Mondays.
    Fetch {
        /// Look back this many hours instead of the default window.
        #[arg(long, conflicts_with = "since")]
        hours: Option<u32>,
        /// Start of the window in the configured timezone (YYYY-MM-DD, "YYYY-MM-DD HH:MM") or RFC 3339.
        #[arg(long)]
        since: Option<String>,
        /// Pretty-print the JSON.
        #[arg(long)]
        pretty: bool,
        /// Ignore the cached user list and fetch it again.
        #[arg(long)]
        refresh_users: bool,
    },
    /// Print the user the token belongs to (sanity check).
    Whoami,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let path = match cli.config {
        Some(p) => p,
        None => config::default_path()?,
    };
    let cfg = config::load(&path)?;
    let tz: Tz = cfg
        .timezone
        .parse()
        .map_err(|e| anyhow!("invalid timezone {:?}: {e}", cfg.timezone))?;
    let client = slack::Slack::new(cfg.token.clone())?;

    match cli.cmd {
        Cmd::Whoami => {
            let a = client.call("auth.test", &[]).await?;
            let out = serde_json::json!({
                "user_id": a["user_id"],
                "user": a["user"],
                "team": a["team"],
                "team_id": a["team_id"],
                "url": a["url"],
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Cmd::Fetch {
            hours,
            since,
            pretty,
            refresh_users,
        } => {
            let now = chrono::Utc::now().with_timezone(&tz);
            let win = window::Window::compute(now, hours, since.as_deref())?;
            let report = fetch::run(&client, &cfg, &win, refresh_users).await?;
            let json = if pretty {
                serde_json::to_string_pretty(&report)?
            } else {
                serde_json::to_string(&report)?
            };
            println!("{json}");
        }
    }
    Ok(())
}
