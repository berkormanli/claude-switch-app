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
        windows_candidates()
            .into_iter()
            .filter_map(|p| {
                let t = std::fs::metadata(p.join("config.json")).ok().map(|m| crate::util::mtime_ms(&m))?;
                Some((t, p))
            })
            // Old copies can be left behind after a reinstall or a data move: use the folder
            // Claude Desktop wrote to most recently.
            .max_by_key(|(t, _)| *t)
            .map(|(_, p)| p)
            .or_else(|| dirs::config_dir().map(|d| d.join("Claude")))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        dirs::config_dir().map(|d| d.join("Claude"))
    }
}

/// Every place Claude Desktop for Windows keeps its data, depending on how and when it was
/// installed:
/// - `%LOCALAPPDATA%\Claude-Data\<package family>`: current packaged (MSIX) installs, including
///   ones from the regular installer. Desktop moves its data here out of the package's
///   virtualized folder and leaves a `.user-data-left.*` marker behind.
/// - `%LOCALAPPDATA%\Packages\<package>\LocalCache\Roaming\Claude`: older packaged installs.
/// - `%APPDATA%\Claude`: classic (Squirrel) installs.
#[cfg(windows)]
fn windows_candidates() -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = vec![];
    let family = |name: &str| {
        let n = name.to_lowercase();
        n.starts_with("claude_") || n.starts_with("anthropicpbc.claude_")
    };
    if let Some(local) = dirs::data_local_dir() {
        for (dir, leaf) in [(local.join("Claude-Data"), None), (local.join("Packages"), Some("LocalCache\\Roaming\\Claude"))] {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if family(&name) {
                        found.push(match leaf {
                            Some(l) => e.path().join(l),
                            None => e.path(),
                        });
                    }
                }
            }
        }
    }
    found.extend(dirs::config_dir().map(|d| d.join("Claude")));
    found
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

fn log_files(data: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let _ = data;
        dirs::home_dir().map(|h| h.join("Library/Logs/Claude/main.log")).into_iter().collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut v = vec![data.join("logs").join("main.log")];
        v.extend(dirs::data_local_dir().map(|d| d.join("Claude").join("logs").join("main.log")));
        v.extend(dirs::config_dir().map(|d| d.join("Claude").join("logs").join("main.log")));
        v.dedup();
        v
    }
}

/// Current size of each of Desktop's logs, to read only what is written after this point.
pub fn log_marks(data: &Path) -> Vec<(PathBuf, u64)> {
    log_files(data)
        .into_iter()
        .map(|p| {
            let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            (p, len)
        })
        .collect()
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// Last account id Desktop's logs mention since `marks` (`accountId=` / `acct:` entries),
/// taken from the log written most recently.
pub fn account_from_logs(marks: &[(PathBuf, u64)]) -> Option<String> {
    marks
        .iter()
        .filter_map(|(path, from)| {
            let mut f = std::fs::File::open(path).ok()?;
            let meta = f.metadata().ok()?;
            let len = meta.len();
            let start = if len < *from { 0 } else { *from }.max(len.saturating_sub(8 << 20));
            f.seek(SeekFrom::Start(start)).ok()?;
            let mut buf = vec![];
            f.read_to_end(&mut buf).ok()?;
            let id = find_last_account(&String::from_utf8_lossy(&buf))?;
            Some((crate::util::mtime_ms(&meta), id))
        })
        .max_by_key(|(t, _)| *t)
        .map(|(_, id)| id)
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
