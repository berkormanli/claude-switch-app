use crate::util::{read_json, store_dir, write_json};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// Anthropic account UUID.
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub org_name: Option<String>,
    /// A Desktop login snapshot exists for this account.
    #[serde(default)]
    pub has_desktop: bool,
    /// A CLI login snapshot exists for this account.
    #[serde(default)]
    pub has_cli: bool,
    #[serde(default)]
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Root {
    /// Name shared by both machines, e.g. "home" or "repos".
    pub name: String,
    /// Local absolute path for this root on this machine.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub device_name: String,
    /// Extra peers to contact directly ("host:port"), for networks where mDNS is blocked.
    #[serde(default)]
    pub peers: Vec<String>,
    #[serde(default)]
    pub roots: Vec<Root>,
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
}

fn default_port() -> u16 {
    47813
}
fn default_interval() -> u64 {
    60
}

impl Default for SyncSettings {
    fn default() -> Self {
        SyncSettings {
            enabled: false,
            port: default_port(),
            device_name: hostname::get().map(|h| h.to_string_lossy().to_string()).unwrap_or_else(|_| "device".into()),
            peers: vec![],
            roots: vec![Root { name: "home".into(), path: crate::util::home().to_string_lossy().to_string() }],
            interval_secs: default_interval(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub sync: SyncSettings,
    /// Windows: last seen Claude Desktop executable, used to relaunch the same install.
    #[serde(default)]
    pub desktop_exe: Option<String>,
    /// Account whose login this app last put into Claude Desktop. Used when Desktop has a
    /// sign-in but has not written its account id to config.json.
    #[serde(default)]
    pub desktop_hint: Option<String>,
    #[serde(default = "new_device_id")]
    pub device_id: String,
}

fn new_device_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl Default for State {
    fn default() -> Self {
        State { accounts: vec![], sync: SyncSettings::default(), desktop_exe: None, desktop_hint: None, device_id: new_device_id() }
    }
}

fn path() -> PathBuf {
    store_dir().join("state.json")
}

impl State {
    pub fn load() -> State {
        match read_json(&path()) {
            Ok(Some(v)) => serde_json::from_value(v).unwrap_or_default(),
            _ => State::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        write_json(&path(), &serde_json::to_value(self)?)
    }

    pub fn find(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut Account> {
        self.accounts.iter_mut().find(|a| a.id == id)
    }

    /// Insert or fetch an account entry.
    pub fn upsert(&mut self, id: &str) -> &mut Account {
        if self.find(id).is_none() {
            self.accounts.push(Account {
                id: id.to_string(),
                label: String::new(),
                added_at: crate::util::now_ms(),
                ..Default::default()
            });
        }
        self.find_mut(id).unwrap()
    }
}

pub fn account_dir(id: &str) -> PathBuf {
    let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    store_dir().join("accounts").join(safe)
}
