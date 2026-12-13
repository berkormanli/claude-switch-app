//! Account state of the Claude Desktop app.
//!
//! The Desktop app keeps its login in Chromium storage (cookies, local/session storage,
//! IndexedDB) plus a few keys in its `config.json` (`oauth:*`, `lastKnownAccountUuid`, ...).
//! Everything else (settings, extensions, VM bundles, Code-tab sessions which are already
//! namespaced per account) is left alone. Cookies and the `oauth:*` values are encrypted by
//! the app with a per-machine key, so snapshots are only usable on the same machine.

use crate::util::{copy_path, read_json, remove_path, write_json};
use anyhow::{Context, Result};
use serde_json::{Map, Value};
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
        // MSIX installs virtualize %APPDATA% into the package folder.
        if let Some(local) = dirs::data_local_dir() {
            if let Ok(rd) = std::fs::read_dir(local.join("Packages")) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with("Claude_") || name.starts_with("AnthropicPBC.Claude") {
                        let p = e.path().join("LocalCache").join("Roaming").join("Claude");
                        if p.join("config.json").exists() {
                            return Some(p);
                        }
                    }
                }
            }
        }
        dirs::config_dir().map(|d| d.join("Claude"))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        dirs::config_dir().map(|d| d.join("Claude"))
    }
}

fn config_path(data: &Path) -> PathBuf {
    data.join("config.json")
}

/// UUID of the account the Desktop app was last signed in with.
pub fn current_account(data: &Path) -> Option<String> {
    if !data.join("Cookies").exists() && !data.join("Network/Cookies").exists() {
        return None;
    }
    read_json(&config_path(data))
        .ok()
        .flatten()?
        .get("lastKnownAccountUuid")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn account_keys(data: &Path) -> Result<Map<String, Value>> {
    let cfg = read_json(&config_path(data))?.unwrap_or(Value::Object(Map::new()));
    Ok(cfg
        .as_object()
        .map(|m| m.iter().filter(|(k, _)| is_account_key(k)).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default())
}

/// Copy the live Desktop login into `dest` (replacing what was there).
pub fn snapshot(data: &Path, dest: &Path) -> Result<()> {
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
    write_json(&staging.join("config-keys.json"), &Value::Object(account_keys(data)?))?;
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
        snapshot(&data, &snap).unwrap();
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
}
