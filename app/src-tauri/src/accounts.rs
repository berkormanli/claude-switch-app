//! Account switching: snapshot the live login, restore another one, restart Claude Desktop.

use crate::store::{account_dir, Account, State};
use crate::util::{read_json, remove_path, short_id, write_json};
use crate::{cli, desktop, procs, secrets};
use anyhow::{anyhow, bail, Result};
use parking_lot::Mutex;
use serde::Serialize;

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Live {
    /// Account the Desktop app is signed in with.
    pub desktop: Option<String>,
    /// Where the Desktop login was looked for and what was found there.
    pub desktop_probe: desktop::Probe,
    /// Account the Claude Code CLI is signed in with.
    pub cli: cli::Live,
}

impl Live {
    pub fn read() -> Live {
        let probe = desktop::data_dir().map(|d| desktop::probe(&d)).unwrap_or_default();
        Live { desktop: probe.account.clone(), desktop_probe: probe, cli: cli::live() }
    }
    pub fn current(&self) -> Option<String> {
        self.desktop.clone().or_else(|| self.cli.uuid.clone())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    #[serde(flatten)]
    pub account: Account,
    pub display: String,
    pub current: bool,
    pub cli_current: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub accounts: Vec<AccountView>,
    pub live: Live,
    pub adding: bool,
    pub busy: bool,
}

#[derive(Debug, Clone)]
struct PendingAdd {
    previous_desktop: Option<String>,
    previous_cli: Option<String>,
    /// Size of Desktop's logs when the add started.
    log_marks: Vec<(std::path::PathBuf, u64)>,
}

pub struct Manager {
    pub state: Mutex<State>,
    busy: Mutex<()>,
    pending_add: Mutex<Option<PendingAdd>>,
}

pub fn display_name(a: &Account) -> String {
    if !a.label.trim().is_empty() {
        a.label.clone()
    } else if let Some(e) = &a.email {
        e.clone()
    } else {
        format!("Account {}", short_id(&a.id))
    }
}

fn apply_cli_profile(a: &mut Account, live: &cli::Live) {
    if live.uuid.as_deref() == Some(a.id.as_str()) {
        if live.email.is_some() {
            a.email = live.email.clone();
        }
        if live.org_name.is_some() {
            a.org_name = live.org_name.clone();
        }
    }
}

impl Manager {
    pub fn new() -> Manager {
        let m = Manager { state: Mutex::new(State::load()), busy: Mutex::new(()), pending_add: Mutex::new(None) };
        let _ = m.refresh_from_live();
        m
    }

    pub fn is_busy(&self) -> bool {
        self.busy.try_lock().is_none()
    }

    pub fn is_adding(&self) -> bool {
        self.pending_add.lock().is_some()
    }

    /// Record accounts that are signed in right now (without snapshotting them).
    /// Returns true if anything visible changed.
    pub fn refresh_from_live(&self) -> Result<bool> {
        let live = Live::read();
        let mut st = self.state.lock();
        let before = serde_json::to_string(&st.accounts)?;
        for id in [live.desktop.clone(), live.cli.uuid.clone()].into_iter().flatten() {
            let a = st.upsert(&id);
            apply_cli_profile(a, &live.cli);
        }
        let changed = serde_json::to_string(&st.accounts)? != before;
        if changed {
            st.save()?;
        }
        Ok(changed)
    }

    pub fn overview(&self) -> Overview {
        let live = Live::read();
        let current = live.current();
        let st = self.state.lock();
        let mut accounts: Vec<AccountView> = st
            .accounts
            .iter()
            .map(|a| AccountView {
                display: display_name(a),
                current: current.as_deref() == Some(a.id.as_str()),
                cli_current: live.cli.uuid.as_deref() == Some(a.id.as_str()),
                account: a.clone(),
            })
            .collect();
        // Current account first, then the rest in the order they were added.
        accounts.sort_by_key(|v| (!v.current, v.account.added_at));
        Overview { accounts, live, adding: self.is_adding(), busy: self.is_busy() }
    }

    // ── snapshots ──────────────────────────────────────────────────────────

    /// Save the live Desktop login under its account. Desktop must not be running.
    fn capture_desktop(&self) -> Result<Option<String>> {
        let Some(data) = desktop::data_dir() else { return Ok(None) };
        let probe = desktop::probe(&data);
        let hint = || self.state.lock().desktop_hint.clone();
        let Some(id) = probe.account.clone().or_else(|| if probe.token { hint() } else { None }) else {
            return Ok(None);
        };
        desktop::snapshot(&data, &account_dir(&id).join("desktop"), &id)?;
        let mut st = self.state.lock();
        st.desktop_hint = Some(id.clone());
        st.upsert(&id).has_desktop = true;
        st.save()?;
        Ok(Some(id))
    }

    /// Save the live CLI login under its account.
    pub fn capture_cli(&self) -> Result<Option<String>> {
        let Some((id, snap)) = cli::snapshot()? else { return Ok(None) };
        secrets::set(&format!("cli:{id}"), &serde_json::to_string(&snap.oauth)?)?;
        let dir = account_dir(&id);
        std::fs::create_dir_all(&dir)?;
        match &snap.account {
            Some(a) => write_json(&dir.join("cli-account.json"), a)?,
            None => remove_path(&dir.join("cli-account.json"))?,
        }
        let live = cli::live();
        let mut st = self.state.lock();
        let a = st.upsert(&id);
        a.has_cli = true;
        apply_cli_profile(a, &live);
        st.save()?;
        Ok(Some(id))
    }

    fn load_cli(&self, id: &str) -> Result<Option<cli::Snapshot>> {
        let Some(oauth) = secrets::get(&format!("cli:{id}"))? else { return Ok(None) };
        let account = read_json(&account_dir(id).join("cli-account.json"))?;
        Ok(Some(cli::Snapshot { oauth: serde_json::from_str(&oauth)?, account }))
    }

    fn quit_desktop(&self) -> Result<Option<String>> {
        let exe = procs::quit_desktop()?;
        if let Some(e) = &exe {
            let mut st = self.state.lock();
            st.desktop_exe = Some(e.clone());
            st.save()?;
        }
        Ok(exe)
    }

    fn launch_desktop(&self) -> Result<()> {
        let hint = self.state.lock().desktop_exe.clone();
        procs::launch_desktop(hint.as_deref())
    }

    // ── switching ──────────────────────────────────────────────────────────

    pub fn switch_to(&self, id: &str) -> Result<()> {
        if self.is_adding() {
            bail!("Finish or cancel adding the new account first.");
        }
        let _guard = self.busy.try_lock().ok_or_else(|| anyhow!("Another switch is already in progress."))?;
        let target = self.state.lock().find(id).cloned().ok_or_else(|| anyhow!("Unknown account"))?;

        self.quit_desktop()?;
        let result = (|| -> Result<()> {
            self.capture_desktop()?;
            self.capture_cli()?;

            if let Some(data) = desktop::data_dir() {
                let snap = account_dir(id).join("desktop");
                if desktop::has_snapshot(&snap) {
                    desktop::restore(&data, &snap)?;
                    self.set_desktop_hint(Some(id))?;
                } else if desktop::current_account(&data).as_deref() != Some(id) {
                    // Never signed in to Desktop with this account here: show the sign-in screen.
                    desktop::clear(&data)?;
                    self.set_desktop_hint(None)?;
                }
            }
            if target.has_cli {
                if let Some(s) = self.load_cli(id)? {
                    cli::restore(&s)?;
                }
            }
            Ok(())
        })();
        // Bring Claude back even if something above failed.
        let launched = self.launch_desktop();
        result?;
        launched
    }

    // ── adding an account ──────────────────────────────────────────────────

    /// Save the current login, sign Claude Desktop out and restart it on the sign-in screen.
    pub fn begin_add(&self) -> Result<()> {
        if self.is_adding() {
            return Ok(());
        }
        let _guard = self.busy.try_lock().ok_or_else(|| anyhow!("A switch is in progress."))?;
        self.quit_desktop()?;
        let result = (|| -> Result<()> {
            let previous_desktop = self.capture_desktop()?;
            let previous_cli = self.capture_cli()?;
            let mut log_marks = vec![];
            if let Some(data) = desktop::data_dir() {
                desktop::clear(&data)?;
                log_marks = desktop::log_marks(&data);
            }
            self.set_desktop_hint(None)?;
            *self.pending_add.lock() = Some(PendingAdd { previous_desktop, previous_cli, log_marks });
            Ok(())
        })();
        let launched = self.launch_desktop();
        result?;
        launched
    }

    pub fn finish_add(&self, label: &str) -> Result<Account> {
        let pending = self.pending_add.lock().clone().ok_or_else(|| anyhow!("No account is being added."))?;
        let live = self.add_live();
        let id = match (&live.desktop, &live.cli.uuid) {
            (Some(d), _) => d.clone(),
            (None, Some(c)) if pending.previous_cli.as_deref() != Some(c.as_str()) => c.clone(),
            _ => bail!("Sign in to Claude Desktop (or the Claude Code CLI) with the new account first."),
        };
        if live.cli.uuid.as_deref() == Some(id.as_str()) {
            self.capture_cli()?;
        }
        let account = {
            let mut st = self.state.lock();
            let a = st.upsert(&id);
            if !label.trim().is_empty() {
                a.label = label.trim().to_string();
            }
            apply_cli_profile(a, &live.cli);
            let a = a.clone();
            if live.desktop.as_deref() == Some(id.as_str()) {
                st.desktop_hint = Some(id.clone());
            }
            st.save()?;
            a
        };
        *self.pending_add.lock() = None;
        Ok(account)
    }

    /// Live state while adding. Desktop can be signed in before it writes the account id
    /// to config.json; its log names the account as soon as it is used, so fall back to that.
    pub fn add_live(&self) -> Live {
        let mut live = Live::read();
        if live.desktop.is_none() && live.desktop_probe.token {
            let marks = self.pending_add.lock().as_ref().map(|p| p.log_marks.clone());
            if let Some(marks) = marks {
                live.desktop = desktop::account_from_logs(&marks);
            }
        }
        live
    }

    fn set_desktop_hint(&self, id: Option<&str>) -> Result<()> {
        let mut st = self.state.lock();
        st.desktop_hint = id.map(str::to_string);
        st.save()
    }

    /// Abandon the add flow and go back to the account that was active before.
    pub fn cancel_add(&self) -> Result<()> {
        let Some(pending) = self.pending_add.lock().take() else { return Ok(()) };
        let _guard = self.busy.try_lock().ok_or_else(|| anyhow!("A switch is in progress."))?;
        self.quit_desktop()?;
        let result = (|| -> Result<()> {
            if let (Some(prev), Some(data)) = (&pending.previous_desktop, desktop::data_dir()) {
                let snap = account_dir(prev).join("desktop");
                if desktop::has_snapshot(&snap) {
                    desktop::restore(&data, &snap)?;
                }
            }
            if let Some(prev) = &pending.previous_cli {
                if let Some(s) = self.load_cli(prev)? {
                    cli::restore(&s)?;
                }
            }
            Ok(())
        })();
        let launched = self.launch_desktop();
        result?;
        launched
    }

    // ── management ─────────────────────────────────────────────────────────

    pub fn rename(&self, id: &str, label: &str) -> Result<()> {
        let mut st = self.state.lock();
        st.find_mut(id).ok_or_else(|| anyhow!("Unknown account"))?.label = label.trim().to_string();
        st.save()
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let live = Live::read();
        if live.desktop.as_deref() == Some(id) || live.cli.uuid.as_deref() == Some(id) {
            bail!("This account is signed in right now. Switch to another account before removing it.");
        }
        secrets::delete(&format!("cli:{id}"))?;
        remove_path(&account_dir(id))?;
        let mut st = self.state.lock();
        st.accounts.retain(|a| a.id != id);
        st.save()
    }
}
