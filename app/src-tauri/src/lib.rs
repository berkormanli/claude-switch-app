mod accounts;
mod cli;
mod desktop;
mod procs;
mod secrets;
mod store;
mod sync;
mod util;

use accounts::{Live, Manager, Overview};
use parking_lot::Mutex;
use serde::Serialize;
use std::io::{Read, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use store::SyncSettings;
use sync::{SyncService, SyncStatus};
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager as _, RunEvent, Runtime, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

const TRAY_ID: &str = "main-tray";

pub struct AppState {
    mgr: Arc<Manager>,
    sync: SyncService,
    switching: AtomicBool,
    cli_child: Mutex<Option<Child>>,
    cli_stdin: Mutex<Option<std::process::ChildStdin>>,
    menu_sig: Mutex<String>,
}

type Res<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?.map_err(err)
}

// ── tray menu ──────────────────────────────────────────────────────────────

fn fmt_time(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map(|t| t.format("%H:%M").to_string()).unwrap_or_default()
}

fn sync_line(s: &SyncStatus) -> String {
    if !s.enabled {
        return "Sync: off".into();
    }
    if s.running {
        return "Sync: syncing…".into();
    }
    if let Some(e) = &s.last_error {
        if !e.starts_with("mDNS") {
            return format!("Sync: {}", truncate(e, 48));
        }
    }
    let ok: Vec<&str> = s.peers.iter().filter(|p| p.error.is_none()).map(|p| p.name.as_str()).collect();
    match (ok.is_empty(), s.last_run) {
        (false, Some(t)) => format!("Sync: {} · {}", ok.join(", "), fmt_time(t)),
        (true, Some(_)) if !s.peers.is_empty() => format!("Sync: {} unreachable", s.peers[0].name),
        _ => "Sync: waiting for another device".into(),
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

struct MenuModel {
    ov: Overview,
    sync: SyncStatus,
    switching: bool,
    autostart: bool,
}

impl MenuModel {
    fn signature(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            serde_json::to_string(&self.ov.accounts).unwrap_or_default(),
            self.ov.live.cli.uuid.clone().unwrap_or_default(),
            self.ov.adding,
            self.switching,
            self.autostart,
            sync_line(&self.sync),
            self.sync.enabled
        )
    }
}

fn menu_model(app: &AppHandle) -> MenuModel {
    let st = app.state::<AppState>();
    MenuModel {
        ov: st.mgr.overview(),
        sync: st.sync.status(),
        switching: st.switching.load(Ordering::SeqCst),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

fn build_menu<R: Runtime>(app: &AppHandle<R>, m: &MenuModel) -> tauri::Result<Menu<R>> {
    let mut items: Vec<Box<dyn IsMenuItem<R>>> = vec![];
    let busy = m.switching || m.ov.busy;

    if m.ov.accounts.is_empty() {
        items.push(Box::new(MenuItem::with_id(app, "noop", "No Claude account found", false, None::<&str>)?));
    }
    for a in &m.ov.accounts {
        let mut text = a.display.clone();
        if let Some(e) = &a.account.email {
            if *e != a.display {
                text = format!("{text}  ({e})");
            }
        }
        items.push(Box::new(CheckMenuItem::with_id(
            app,
            format!("acct:{}", a.account.id),
            text,
            !busy && !m.ov.adding,
            a.current,
            None::<&str>,
        )?));
    }
    // Say so when the CLI is signed in with a different account than Desktop.
    if let (Some(cli), Some(cur)) = (&m.ov.live.cli.uuid, m.ov.accounts.iter().find(|a| a.current)) {
        if *cli != cur.account.id {
            let who = m
                .ov
                .accounts
                .iter()
                .find(|a| a.account.id == *cli)
                .map(|a| a.display.clone())
                .unwrap_or_else(|| "another account".into());
            items.push(Box::new(MenuItem::with_id(app, "noop", format!("Claude Code CLI: {who}"), false, None::<&str>)?));
        }
    }
    if m.switching {
        items.push(Box::new(MenuItem::with_id(app, "noop", "Switching… Claude will restart", false, None::<&str>)?));
    }
    items.push(Box::new(PredefinedMenuItem::separator(app)?));
    if m.ov.adding {
        items.push(Box::new(MenuItem::with_id(app, "add", "Continue Adding Account…", true, None::<&str>)?));
        items.push(Box::new(MenuItem::with_id(app, "add-cancel", "Cancel Adding Account", true, None::<&str>)?));
    } else {
        items.push(Box::new(MenuItem::with_id(app, "add", "Add Account…", !busy, None::<&str>)?));
    }
    items.push(Box::new(MenuItem::with_id(app, "manage", "Manage Accounts…", true, None::<&str>)?));
    items.push(Box::new(PredefinedMenuItem::separator(app)?));
    items.push(Box::new(MenuItem::with_id(app, "noop", sync_line(&m.sync), false, None::<&str>)?));
    items.push(Box::new(MenuItem::with_id(app, "sync-now", "Sync Now", m.sync.enabled && !m.sync.running, None::<&str>)?));
    items.push(Box::new(MenuItem::with_id(app, "sync-settings", "Sync Settings…", true, None::<&str>)?));
    items.push(Box::new(PredefinedMenuItem::separator(app)?));
    items.push(Box::new(CheckMenuItem::with_id(app, "autostart", "Open at Login", true, m.autostart, None::<&str>)?));
    items.push(Box::new(MenuItem::with_id(app, "quit", "Quit Claude Switch", true, None::<&str>)?));

    let refs: Vec<&dyn IsMenuItem<R>> = items.iter().map(|b| b.as_ref()).collect();
    Menu::with_items(app, &refs)
}

/// Rebuild the tray menu (off the main thread for the slow parts) and notify open windows.
fn refresh(app: &AppHandle, force: bool) {
    let app = app.clone();
    std::thread::spawn(move || {
        let model = menu_model(&app);
        let sig = model.signature();
        {
            let st = app.state::<AppState>();
            let mut last = st.menu_sig.lock();
            if !force && *last == sig {
                return;
            }
            *last = sig;
        }
        let _ = app.emit("state-changed", &model.ov);
        let _ = app.emit("sync-status", &model.sync);
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let (Some(tray), Ok(menu)) = (handle.tray_by_id(TRAY_ID), build_menu(&handle, &model)) {
                let _ = tray.set_menu(Some(menu));
                let current = model.ov.accounts.iter().find(|a| a.current).map(|a| a.display.clone());
                let _ = tray.set_tooltip(Some(match current {
                    Some(c) => format!("Claude Switch — {c}"),
                    None => "Claude Switch".to_string(),
                }));
            }
        });
    });
}

fn show_error(app: &AppHandle, msg: impl Into<String>) {
    app.dialog().message(msg.into()).title("Claude Switch").kind(MessageDialogKind::Error).show(|_| {});
}

fn start_switch(app: &AppHandle, id: String) {
    let st = app.state::<AppState>();
    if st.switching.swap(true, Ordering::SeqCst) {
        return;
    }
    refresh(app, true);
    let app = app.clone();
    std::thread::spawn(move || {
        let st = app.state::<AppState>();
        let result = st.mgr.switch_to(&id);
        st.switching.store(false, Ordering::SeqCst);
        if let Err(e) = result {
            show_error(&app, format!("Could not switch accounts.\n\n{e:#}"));
        }
        refresh(&app, true);
    });
}

fn open_window(app: &AppHandle, route: &str) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval(&format!("window.__route && window.__route('{route}')"));
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(app, "main", WebviewUrl::App(format!("index.html#{route}").into()))
        .title("Claude Switch")
        .inner_size(560.0, 640.0)
        .min_inner_size(460.0, 480.0)
        .center()
        .focused(true)
        .build();
    if let Ok(w) = built {
        let _ = w.set_focus();
    }
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "add" => open_window(app, "add"),
        "add-cancel" => {
            let app = app.clone();
            std::thread::spawn(move || {
                if let Err(e) = app.state::<AppState>().mgr.cancel_add() {
                    show_error(&app, format!("{e:#}"));
                }
                refresh(&app, true);
            });
        }
        "manage" => open_window(app, "accounts"),
        "sync-now" => app.state::<AppState>().sync.trigger(),
        "sync-settings" => open_window(app, "sync"),
        "autostart" => {
            let al = app.autolaunch();
            let _ = if al.is_enabled().unwrap_or(false) { al.disable() } else { al.enable() };
            refresh(app, true);
        }
        "quit" => app.exit(0),
        other => {
            if let Some(acct) = other.strip_prefix("acct:") {
                let current = app.state::<AppState>().mgr.overview().live.current();
                if current.as_deref() == Some(acct) {
                    refresh(app, true); // undo the checkbox toggle
                } else {
                    start_switch(app, acct.to_string());
                }
            }
        }
    }
}

// ── commands ───────────────────────────────────────────────────────────────

#[tauri::command]
async fn overview(state: State<'_, AppState>) -> Res<Overview> {
    let mgr = state.mgr.clone();
    blocking(move || Ok(mgr.overview())).await
}

#[tauri::command]
fn switch_account(app: AppHandle, id: String) {
    start_switch(&app, id);
}

#[tauri::command]
async fn add_begin(app: AppHandle, state: State<'_, AppState>) -> Res<()> {
    let mgr = state.mgr.clone();
    let r = blocking(move || mgr.begin_add()).await;
    refresh(&app, true);
    r
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddStatus {
    adding: bool,
    live: Live,
}

#[tauri::command]
async fn add_status(state: State<'_, AppState>) -> Res<AddStatus> {
    let mgr = state.mgr.clone();
    blocking(move || Ok(AddStatus { adding: mgr.is_adding(), live: mgr.add_live() })).await
}

#[tauri::command]
async fn add_finish(app: AppHandle, state: State<'_, AppState>, label: String) -> Res<store::Account> {
    let mgr = state.mgr.clone();
    let r = blocking(move || mgr.finish_add(&label)).await;
    refresh(&app, true);
    r
}

#[tauri::command]
async fn add_cancel(app: AppHandle, state: State<'_, AppState>) -> Res<()> {
    let mgr = state.mgr.clone();
    let r = blocking(move || mgr.cancel_add()).await;
    refresh(&app, true);
    r
}

#[tauri::command]
async fn rename_account(app: AppHandle, state: State<'_, AppState>, id: String, label: String) -> Res<()> {
    state.mgr.rename(&id, &label).map_err(err)?;
    refresh(&app, true);
    Ok(())
}

#[tauri::command]
async fn remove_account(app: AppHandle, state: State<'_, AppState>, id: String) -> Res<()> {
    let mgr = state.mgr.clone();
    let r = blocking(move || mgr.remove(&id)).await;
    refresh(&app, true);
    r
}

/// Run `claude auth login`, streaming its output to the window. Returns the CLI account afterwards.
#[tauri::command]
async fn cli_login(app: AppHandle) -> Res<cli::Live> {
    let handle = app.clone();
    let r = blocking(move || {
        let st = handle.state::<AppState>();
        let mut cmd = cli::login_command()
            .ok_or_else(|| anyhow::anyhow!("Could not find the Claude Code CLI (`claude`). Install it first."))?;
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        *st.cli_stdin.lock() = child.stdin.take();
        for mut pipe in [
            child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
            child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let h = handle.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let _ = h.emit("cli-login-output", String::from_utf8_lossy(&buf[..n]).to_string());
                }
            });
        }
        *st.cli_child.lock() = Some(child);
        let status = loop {
            std::thread::sleep(Duration::from_millis(300));
            let mut guard = st.cli_child.lock();
            match guard.as_mut() {
                None => break None, // cancelled
                Some(c) => {
                    if let Some(s) = c.try_wait()? {
                        guard.take();
                        break Some(s);
                    }
                }
            }
        };
        *st.cli_stdin.lock() = None;
        match status {
            None => anyhow::bail!("Login cancelled."),
            Some(s) if !s.success() => anyhow::bail!("`claude auth login` exited with {s}"),
            Some(_) => {}
        }
        st.mgr.capture_cli()?;
        Ok(cli::live())
    })
    .await;
    refresh(&app, true);
    r
}

#[tauri::command]
fn cli_login_input(state: State<'_, AppState>, text: String) -> Res<()> {
    let mut g = state.cli_stdin.lock();
    let stdin = g.as_mut().ok_or("The login process is not running.")?;
    stdin.write_all(format!("{}\n", text.trim()).as_bytes()).map_err(err)?;
    stdin.flush().map_err(err)
}

#[tauri::command]
fn cli_login_cancel(state: State<'_, AppState>) {
    if let Some(mut c) = state.cli_child.lock().take() {
        let _ = c.kill();
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncSettingsView {
    settings: SyncSettings,
    has_passphrase: bool,
    device_id: String,
}

#[tauri::command]
async fn sync_settings(state: State<'_, AppState>) -> Res<SyncSettingsView> {
    let mgr = state.mgr.clone();
    blocking(move || {
        let st = mgr.state.lock();
        Ok(SyncSettingsView {
            settings: st.sync.clone(),
            has_passphrase: secrets::get(sync::PASSPHRASE_KEY)?.is_some(),
            device_id: st.device_id.clone(),
        })
    })
    .await
}

#[tauri::command]
async fn save_sync_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: SyncSettings,
    passphrase: Option<String>,
) -> Res<()> {
    let mgr = state.mgr.clone();
    let svc = state.sync.clone();
    let r = blocking(move || {
        {
            let mut st = mgr.state.lock();
            st.sync = settings.clone();
            st.save()?;
        }
        svc.configure(settings, passphrase)
    })
    .await;
    refresh(&app, true);
    r
}

#[tauri::command]
fn sync_status(state: State<'_, AppState>) -> SyncStatus {
    state.sync.status()
}

#[tauri::command]
fn sync_now(state: State<'_, AppState>) {
    state.sync.trigger();
}

// ── app ────────────────────────────────────────────────────────────────────

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| open_window(app, "accounts")))
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            overview,
            switch_account,
            add_begin,
            add_status,
            add_finish,
            add_cancel,
            rename_account,
            remove_account,
            cli_login,
            cli_login_input,
            cli_login_cancel,
            sync_settings,
            save_sync_settings,
            sync_status,
            sync_now
        ])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let mgr = Arc::new(Manager::new());
            let (device_id, sync_settings) = {
                let st = mgr.state.lock();
                (st.device_id.clone(), st.sync.clone())
            };
            let _ = mgr.state.lock().save();
            let sync = SyncService::new(device_id, sync_settings);
            app.manage(AppState {
                mgr: mgr.clone(),
                sync: sync.clone(),
                switching: AtomicBool::new(false),
                cli_child: Mutex::new(None),
                cli_stdin: Mutex::new(None),
                menu_sig: Mutex::new(String::new()),
            });

            #[cfg(target_os = "macos")]
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray-template.png"))?;
            #[cfg(not(target_os = "macos"))]
            let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray-light.png"))?;

            let handle = app.handle().clone();
            let initial = build_menu(&handle, &menu_model(&handle))?;
            let tray = TrayIconBuilder::with_id(TRAY_ID)
                .icon_templated(icon)
                .menu(&initial)
                .tooltip("Claude Switch")
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
                .build(app)?;
            let _ = tray;

            let h = handle.clone();
            sync.on_change(move || refresh(&h, false));
            let _ = sync.restart();

            // Notice logins/logouts made outside the app.
            let h = handle.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(8));
                let st = h.state::<AppState>();
                if !st.switching.load(Ordering::SeqCst) && !st.mgr.is_busy() {
                    let _ = st.mgr.refresh_from_live();
                }
                refresh(&h, false);
            });
            refresh(&handle, true);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Claude Switch");

    app.run(|_app, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            // Keep running in the menu bar / tray when the window is closed.
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}
