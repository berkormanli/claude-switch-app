//! Account state of the Claude Code CLI (default `~/.claude` config).
//!
//! Login lives in two places:
//!  - credentials blob: macOS Keychain item "Claude Code-credentials", elsewhere
//!    `~/.claude/.credentials.json`. Only its `claudeAiOauth` key is per-account; other
//!    keys (e.g. `mcpOAuth`) are left in place so MCP logins stay shared.
//!  - `oauthAccount` in `~/.claude.json` (email, org, ...).

use crate::util::{command, home, read_json, write_json};
#[cfg(not(target_os = "macos"))]
use crate::util::write_atomic;
use anyhow::Result;
#[cfg(target_os = "macos")]
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::PathBuf;

#[cfg(target_os = "macos")]
const KC_SERVICE: &str = "Claude Code-credentials";

fn claude_json() -> PathBuf {
    home().join(".claude.json")
}

#[cfg(not(target_os = "macos"))]
fn credentials_file() -> PathBuf {
    home().join(".claude").join(".credentials.json")
}

#[cfg(target_os = "macos")]
fn kc_account() -> String {
    std::env::var("USER").unwrap_or_else(|_| {
        home().file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    })
}

fn read_blob() -> Result<Option<Value>> {
    #[cfg(target_os = "macos")]
    {
        match crate::secrets::keychain::read(KC_SERVICE, &kc_account())? {
            Some(s) => Ok(Some(serde_json::from_str(&s).context("parse Claude Code credentials")?)),
            None => Ok(None),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        read_json(&credentials_file())
    }
}

fn write_blob(v: &Value) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        crate::secrets::keychain::write(KC_SERVICE, &kc_account(), &serde_json::to_string(v)?)
    }
    #[cfg(not(target_os = "macos"))]
    {
        write_atomic(&credentials_file(), &serde_json::to_vec(v)?)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Live {
    pub uuid: Option<String>,
    pub email: Option<String>,
    pub org_name: Option<String>,
}

fn oauth_account() -> Option<Value> {
    read_json(&claude_json()).ok().flatten()?.get("oauthAccount").cloned()
}

pub fn live() -> Live {
    let blob_uuid = read_blob()
        .ok()
        .flatten()
        .and_then(|b| b.get("claudeAiOauth").cloned())
        .and_then(|o| o.get("accountUuid").and_then(|u| u.as_str()).map(str::to_string));
    let acct = oauth_account();
    let acct_uuid = acct.as_ref().and_then(|a| a.get("accountUuid")).and_then(|u| u.as_str()).map(str::to_string);
    let has_token = read_blob().ok().flatten().map(|b| b.get("claudeAiOauth").is_some()).unwrap_or(false);
    if !has_token {
        return Live::default();
    }
    let uuid = blob_uuid.or(acct_uuid.clone());
    let same = uuid.is_some() && uuid == acct_uuid;
    Live {
        email: acct.as_ref().filter(|_| same).and_then(|a| a.get("emailAddress")).and_then(|e| e.as_str()).map(str::to_string),
        org_name: acct.as_ref().filter(|_| same).and_then(|a| a.get("organizationName")).and_then(|e| e.as_str()).map(str::to_string),
        uuid,
    }
}

/// Per-account CLI login: the `claudeAiOauth` token object (secret) and `oauthAccount` (profile).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub oauth: Value,
    pub account: Option<Value>,
}

pub fn snapshot() -> Result<Option<(String, Snapshot)>> {
    let Some(blob) = read_blob()? else { return Ok(None) };
    let Some(oauth) = blob.get("claudeAiOauth").cloned() else { return Ok(None) };
    let account = oauth_account();
    let uuid = oauth
        .get("accountUuid")
        .and_then(|u| u.as_str())
        .or_else(|| account.as_ref()?.get("accountUuid")?.as_str())
        .map(str::to_string);
    Ok(uuid.map(|u| (u, Snapshot { oauth, account })))
}

pub fn restore(s: &Snapshot) -> Result<()> {
    let mut blob = read_blob()?.unwrap_or(Value::Object(Map::new()));
    if let Some(m) = blob.as_object_mut() {
        m.insert("claudeAiOauth".into(), s.oauth.clone());
    }
    write_blob(&blob)?;

    let path = claude_json();
    let mut cfg = read_json(&path)?.unwrap_or(Value::Object(Map::new()));
    if let Some(m) = cfg.as_object_mut() {
        match &s.account {
            Some(a) => {
                m.insert("oauthAccount".into(), a.clone());
            }
            None => {
                m.remove("oauthAccount");
            }
        }
    }
    write_json(&path, &cfg)?;
    Ok(())
}

/// Locate the `claude` executable. GUI apps don't inherit the shell PATH, so look in the
/// usual install locations before asking a login shell.
pub fn find_claude() -> Option<PathBuf> {
    let h = home();
    #[cfg(windows)]
    let candidates = vec![
        h.join(".local").join("bin").join("claude.exe"),
        dirs::data_dir().map(|d| d.join("npm").join("claude.cmd")).unwrap_or_default(),
        h.join(".claude").join("local").join("claude.exe"),
    ];
    #[cfg(not(windows))]
    let candidates = vec![
        h.join(".local/bin/claude"),
        h.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
        h.join(".npm-global/bin/claude"),
        h.join(".bun/bin/claude"),
    ];
    if let Some(p) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    #[cfg(windows)]
    let out = command("where.exe").arg("claude").output().ok()?;
    #[cfg(not(windows))]
    let out = {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        command(shell).args(["-lc", "command -v claude"]).output().ok()?
    };
    let first = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    let p = PathBuf::from(first);
    p.is_file().then_some(p)
}

pub fn login_command() -> Option<std::process::Command> {
    let exe = find_claude()?;
    let mut c = command(&exe);
    c.args(["auth", "login"]);
    // Make sure the default profile is used even if the app was started from a shell
    // that had CLAUDE_CONFIG_DIR set.
    c.env_remove("CLAUDE_CONFIG_DIR");
    Some(c)
}
