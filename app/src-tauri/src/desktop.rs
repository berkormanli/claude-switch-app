//! Account state of the Claude Desktop app.
//!
//! The Desktop app keeps its login in Chromium storage (cookies, local/session storage,
//! IndexedDB) plus a few keys in its `config.json` (`oauth:*`, `lastKnownAccountUuid`, ...).
//! Everything else (settings, extensions, VM bundles, Code-tab sessions which are already
//! namespaced per account) is left alone. Cookies and the `oauth:*` values are encrypted by
//! the app with a per-machine key, so snapshots are only usable on the same machine.

use crate::util::{copy_path, read_json, remove_path, write_json};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const AUTH_ITEMS: &[&str] = &[
    "Cookies",
    "Cookies-journal",
    "Network/Cookies",
    "Network/Cookies-journal",
    "Local Storage",
    "Session Storage",
    "IndexedDB",
    "WebStorage",
];

fn is_account_key(k: &str) -> bool {
    k.starts_with("oauth:") || k == "lastKnownAccountUuid" || k == "lastActiveOrgUuid"
}

pub fn data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        dirs::data_dir().map(|d| d.join("Claude"))
    }
    #[cfg(windows)]
    {
        // A Store/MSIX install keeps its data under Packages\<package>\LocalCache, a regular
        // install under %APPDATA%. Old copies of either can be left behind, so use the one
        // Claude Desktop wrote to most recently.
        let mut found: Vec<PathBuf> = vec![];
        if let Some(local) = dirs::data_local_dir() {
            if let Ok(rd) = std::fs::read_dir(local.join("Packages")) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with("claude_") || name.starts_with("anthropic") {
                        found.push(e.path().join("LocalCache").join("Roaming").join("Claude"));
                    }
                }
            }
        }
        let roaming = dirs::config_dir().map(|d| d.join("Claude"));
        found.extend(roaming.clone());
        found
            .into_iter()
            .filter_map(|p| {
                let t = std::fs::metadata(p.join("config.json")).ok().map(|m| crate::util::mtime_ms(&m))?;
                Some((t, p))
            })
            .max_by_key(|(t, _)| *t)
            .map(|(_, p)| p)
            .or(roaming)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        dirs::config_dir().map(|d| d.join("Claude"))
    }
}

fn config_path(data: &Path) -> PathBuf {
    data.join("config.json")
}

/// What the Desktop data folder says about the login, for detection and diagnostics.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Probe {
    pub dir: Option<String>,
    /// A sign-in token is stored (Desktop writes it as soon as sign-in completes).
    pub token: bool,
    pub cookies: bool,
    /// Account id Desktop recorded for that sign-in.
    pub account: Option<String>,
}

pub fn probe(data: &Path) -> Probe {
    let cfg = read_json(&config_path(data)).ok().flatten();
    let obj = cfg.as_ref().and_then(Value::as_object);
    let token = obj.map(|m| m.keys().any(|k| k.starts_with("oauth:tokenCache"))).unwrap_or(false);
    let cookies = ["Cookies", "Network/Cookies"].iter().any(|c| data.join(c).exists());
    let account = obj
        .and_then(|m| m.get("lastKnownAccountUuid"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .filter(|_| token || cookies);
    Probe { dir: Some(data.display().to_string()), token, cookies, account }
}

/// UUID of the account the Desktop app is signed in with.
pub fn current_account(data: &Path) -> Option<String> {
    probe(data).account
}

fn account_keys(data: &Path) -> Result<Map<String, Value>> {
    let cfg = read_json(&config_path(data))?.unwrap_or(Value::Object(Map::new()));
    Ok(cfg
        .as_object()
        .map(|m| m.iter().filter(|(k, _)| is_account_key(k)).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default())
}

/// Copy the live Desktop login of account `id` into `dest` (replacing what was there).
pub fn snapshot(data: &Path, dest: &Path, id: &str) -> Result<()> {
    let staging = dest.with_extension("new");
    remove_path(&staging)?;
    std::fs::create_dir_all(staging.join("files"))?;
    for item in AUTH_ITEMS {
        let src = data.join(item);
        if src.exists() {
            copy_path(&src, &staging.join("files").join(item))
                .with_context(|| format!("snapshot {item}"))?;
        }
    }
    let mut keys = account_keys(data)?;
    // Record the id even if Desktop had not written it yet, so detection works after restore.
    keys.insert("lastKnownAccountUuid".into(), Value::String(id.to_string()));
    write_json(&staging.join("config-keys.json"), &Value::Object(keys))?;
    remove_path(dest)?;
    std::fs::rename(&staging, dest)?;
    Ok(())
}

/// Remove the Desktop login so the app shows its sign-in screen on next launch.
pub fn clear(data: &Path) -> Result<()> {
    for item in AUTH_ITEMS {
        remove_path(&data.join(item))?;
    }
    let path = config_path(data);
    if let Some(mut cfg) = read_json(&path)? {
        if let Some(m) = cfg.as_object_mut() {
            m.retain(|k, _| !is_account_key(k));
        }
        write_json(&path, &cfg)?;
    }
    Ok(())
}

/// Replace the live Desktop login with a snapshot made by [`snapshot`].
pub fn restore(data: &Path, src: &Path) -> Result<()> {
    clear(data)?;
    for item in AUTH_ITEMS {
        let from = src.join("files").join(item);
        if from.exists() {
            copy_path(&from, &data.join(item)).with_context(|| format!("restore {item}"))?;
        }
    }
    let saved = read_json(&src.join("config-keys.json"))?.unwrap_or(Value::Object(Map::new()));
    let path = config_path(data);
    let mut cfg = read_json(&path)?.unwrap_or(Value::Object(Map::new()));
    if let (Some(m), Some(s)) = (cfg.as_object_mut(), saved.as_object()) {
        for (k, v) in s {
            m.insert(k.clone(), v.clone());
        }
    }
    write_json(&path, &cfg)?;
    Ok(())
}

fn log_file(data: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let _ = data;
        dirs::home_dir().map(|h| h.join("Library/Logs/Claude/main.log"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(data.join("logs").join("main.log"))
    }
}

/// Current size of Desktop's main log, to read only what is written after this point.
pub fn log_len(data: &Path) -> u64 {
    log_file(data).and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0)
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Last account id Desktop's log mentions after byte `from` (`accountId=` / `acct:` entries).
pub fn account_from_log(data: &Path, from: u64) -> Option<String> {
    let mut f = std::fs::File::open(log_file(data)?).ok()?;
    let len = f.metadata().ok()?.len();
    let start = if len < from { 0 } else { from }.max(len.saturating_sub(8 << 20));
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![];
    f.read_to_end(&mut buf).ok()?;
    find_last_account(&String::from_utf8_lossy(&buf))
}

fn find_last_account(text: &str) -> Option<String> {
    ["accountId=", "cacheKey=acct:"]
        .iter()
        .flat_map(|pat| text.match_indices(pat).map(move |(i, _)| i + pat.len()))
        .filter_map(|i| text.get(i..i + 36).filter(|s| is_uuid(s)).map(|s| (i, s.to_string())))
        .max_by_key(|(i, _)| *i)
        .map(|(_, s)| s)
}

pub fn has_snapshot(dir: &Path) -> bool {
    dir.join("config-keys.json").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_clear_restore_roundtrip() {
        let base = std::env::temp_dir().join(format!("cs-desktop-test-{}", std::process::id()));
        let data = base.join("Claude");
        let snap = base.join("snap");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(data.join("Local Storage/leveldb")).unwrap();
        std::fs::write(data.join("Cookies"), b"cookie-a").unwrap();
        std::fs::write(data.join("Local Storage/leveldb/000003.log"), b"ls-a").unwrap();
        std::fs::write(data.join("unrelated.txt"), b"keep").unwrap();
        write_json(
            &data.join("config.json"),
            &serde_json::json!({"scale": 1, "oauth:tokenCache": "enc-a", "lastKnownAccountUuid": "acct-a"}),
        )
        .unwrap();

        assert_eq!(current_account(&data).as_deref(), Some("acct-a"));
        snapshot(&data, &snap, "acct-a").unwrap();
        clear(&data).unwrap();
        assert_eq!(current_account(&data), None);
        assert!(!data.join("Cookies").exists());
        assert!(data.join("unrelated.txt").exists());
        let cfg = read_json(&data.join("config.json")).unwrap().unwrap();
        assert_eq!(cfg["scale"], 1);
        assert!(cfg.get("oauth:tokenCache").is_none());

        restore(&data, &snap).unwrap();
        assert_eq!(std::fs::read(data.join("Cookies")).unwrap(), b"cookie-a");
        assert_eq!(std::fs::read(data.join("Local Storage/leveldb/000003.log")).unwrap(), b"ls-a");
        assert_eq!(current_account(&data).as_deref(), Some("acct-a"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn account_from_log_lines() {
        let log = "x accountId=11111111-2222-3333-4444-555555555555, orgId=a\n\
                   y lookup cacheKey=acct:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee|f:1\n\
                   z accountId=not-a-uuid";
        assert_eq!(find_last_account(log).as_deref(), Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert_eq!(find_last_account("nothing here"), None);
    }
}
