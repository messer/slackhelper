# Installing slackhelper

## 1. Build

Requires a Rust toolchain.

```bash
cargo build --release
```

The binary is `target/release/slackhelper`. Copy it somewhere on your `PATH` if you like.

## 2. Create the Slack app

1. Go to https://api.slack.com/apps and click **Create New App** → **From a manifest**.
2. Pick your workspace and paste:

   ```yaml
   display_information:
     name: slackhelper
   oauth_config:
     scopes:
       user:
         - channels:read
         - groups:read
         - channels:history
         - groups:history
         - users:read
         - search:read
   settings:
     org_deploy_enabled: false
     socket_mode_enabled: false
     token_rotation_enabled: false
   ```

3. Click **Create**.

The scopes are read-only, so the app cannot post anything. Token rotation is off so the token does not expire.

## 3. Get the token

1. In the app settings, open **OAuth & Permissions** → **Install to Workspace** → **Allow**.
   If your workspace requires admin approval for apps, this sends a request to an admin instead.
2. Copy the **User OAuth Token** (starts with `xoxp-`). Do not use the Bot token (`xoxb-`).

The token can read every channel you are in, so treat it like a password.

## 4. Create the config

```bash
mkdir -p ~/.config/slackhelper
```

```bash
nano ~/.config/slackhelper/config.toml
```

Add one line with your token, then save:

```toml
token = "xoxp-your-token-here"
```

Make the file private (the tool refuses to run otherwise):

```bash
chmod 600 ~/.config/slackhelper/config.toml
```

## 5. Check it

```bash
slackhelper whoami
```

This prints your user ID and workspace URL. Then try a fetch:

```bash
slackhelper fetch --pretty
```

## Optional settings

Add any of these to `config.toml`. The values shown are the defaults.

```toml
timezone = "America/New_York"
concurrency = 8                 # parallel channel/thread reads
# workspace_domain = "acme"     # permalink host; normally taken from Slack

[noise]
channel_patterns = ["sentry", "alerts", "ci", "devops"]
escalation_keywords = ["incident", "customer", "rollback", "postmortem", "outage", "down", "revert"]
```

## Troubleshooting

| Error | Fix |
|---|---|
| `config not found` | Create `~/.config/slackhelper/config.toml`, or pass `--config <path>`. |
| `readable by group/others` | `chmod 600 ~/.config/slackhelper/config.toml` |
| `token must be a Slack user token (xoxp-...)` | You copied the Bot token. Use the User OAuth Token. |
| `invalid_auth` | Token is wrong or was revoked. Reinstall the app and copy the token again. |
| `missing_scope` | A scope is missing. Add it under **OAuth & Permissions** → **User Token Scopes**, reinstall, and copy the new token. |
| Stale user names | Run `slackhelper fetch --refresh-users`. |
