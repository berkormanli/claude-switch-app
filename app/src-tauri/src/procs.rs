//! Finding, quitting and relaunching the Claude Desktop app.

use crate::util::command;
use anyhow::Result;
#[cfg(windows)]
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
pub const MAC_BUNDLE_ID: &str = "com.anthropic.claudefordesktop";

#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub exe: String,
}

#[cfg(unix)]
fn list() -> Vec<Proc> {
    // On macOS `comm` is the full executable path.
    let out = match command("/bin/ps").args(["-axo", "pid=,ppid=,comm="]).output() {
        Ok(o) => o,
        Err(_) => return vec![],
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, rest) = l.split_once(char::is_whitespace)?;
            let rest = rest.trim_start();
            let (ppid, exe) = rest.split_once(char::is_whitespace)?;
            Some(Proc { pid: pid.parse().ok()?, ppid: ppid.parse().ok()?, exe: exe.trim().to_string() })
        })
        .collect()
}

#[cfg(windows)]
fn list() -> Vec<Proc> {
    let script = "Get-CimInstance Win32_Process -Filter \"Name='claude.exe'\" | ForEach-Object { \"$($_.ProcessId)|$($_.ParentProcessId)|$($_.ExecutablePath)\" }";
    let out = match command("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", script]).output() {
        Ok(o) => o,
        Err(_) => return vec![],
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.trim().splitn(3, '|');
            Some(Proc {
                pid: it.next()?.parse().ok()?,
                ppid: it.next()?.parse().ok()?,
                exe: it.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// Is this executable the Claude Desktop app's main process (not the Claude Code CLI)?
fn is_desktop_exe(exe: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        exe.ends_with(".app/Contents/MacOS/Claude")
    }
    #[cfg(windows)]
    {
        let lower = exe.to_lowercase().replace('/', "\\");
        lower.ends_with("\\claude.exe")
            && !lower.contains("\\.local\\bin\\")
            && !lower.contains("node_modules")
            && !lower.contains("\\.claude\\")
            && !lower.contains("\\claude code\\")
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        exe.ends_with("/claude-desktop") || exe.ends_with("/Claude")
    }
}

pub fn desktop_procs() -> Vec<Proc> {
    let all = list();
    let desktop: Vec<Proc> = all.iter().filter(|p| is_desktop_exe(&p.exe)).cloned().collect();
    // Keep only the top of each Desktop process tree.
    desktop
        .iter()
        .filter(|p| !desktop.iter().any(|q| q.pid == p.ppid))
        .cloned()
        .collect()
}

pub fn desktop_running() -> bool {
    !desktop_procs().is_empty()
}

fn wait_gone(timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !desktop_running() {
            return true;
        }
        sleep(Duration::from_millis(400));
    }
    !desktop_running()
}

/// Quit Claude Desktop. Returns the main executable path if it was running
/// (used on Windows to relaunch the same install).
pub fn quit_desktop() -> Result<Option<String>> {
    let procs = desktop_procs();
    if procs.is_empty() {
        return Ok(None);
    }
    let exe = procs[0].exe.clone();

    #[cfg(target_os = "macos")]
    {
        let _ = command("/usr/bin/osascript")
            .args(["-e", &format!("tell application id \"{MAC_BUNDLE_ID}\" to quit")])
            .output();
        if !wait_gone(Duration::from_secs(15)) {
            for p in desktop_procs() {
                let _ = command("/bin/kill").args(["-TERM", &p.pid.to_string()]).output();
            }
            if !wait_gone(Duration::from_secs(6)) {
                for p in desktop_procs() {
                    let _ = command("/bin/kill").args(["-KILL", &p.pid.to_string()]).output();
                }
                wait_gone(Duration::from_secs(3));
            }
        }
    }

    #[cfg(windows)]
    {
        for p in &procs {
            let _ = command("taskkill").args(["/PID", &p.pid.to_string(), "/T"]).output();
        }
        if !wait_gone(Duration::from_secs(10)) {
            for p in desktop_procs() {
                let _ = command("taskkill").args(["/F", "/T", "/PID", &p.pid.to_string()]).output();
            }
            wait_gone(Duration::from_secs(5));
        }
    }

    if desktop_running() {
        anyhow::bail!("Claude Desktop did not quit. Quit it manually and try again.");
    }
    // Let helper processes release their file handles.
    sleep(Duration::from_millis(1200));
    Ok(Some(exe))
}

#[cfg(windows)]
fn windows_default_exe() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("AnthropicClaude").join("claude.exe"))
}

#[cfg(windows)]
fn windows_start_app_id() -> Option<String> {
    let out = command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-StartApps | Where-Object { $_.Name -eq 'Claude' } | Select-Object -First 1 -ExpandProperty AppID",
        ])
        .output()
        .ok()?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if id.is_empty() { None } else { Some(id) }
}

pub fn launch_desktop(_hint_exe: Option<&str>) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let st = command("/usr/bin/open").args(["-b", MAC_BUNDLE_ID]).status()?;
        if !st.success() {
            anyhow::bail!("could not launch Claude Desktop (open -b {MAC_BUNDLE_ID} failed)");
        }
    }
    #[cfg(windows)]
    {
        if let Some(exe) = _hint_exe.filter(|e| PathBuf::from(e).exists() && !e.to_lowercase().contains("\\windowsapps\\")) {
            // Squirrel installs keep a versioned app-x.y.z folder; prefer the stable launcher one level up.
            let p = PathBuf::from(exe);
            let launcher = p.parent().and_then(|d| d.parent()).map(|d| d.join("claude.exe")).filter(|l| l.exists());
            command(launcher.unwrap_or(p)).spawn()?;
            return Ok(());
        }
        if let Some(id) = windows_start_app_id() {
            command("explorer.exe").arg(format!("shell:AppsFolder\\{id}")).spawn()?;
            return Ok(());
        }
        if let Some(exe) = windows_default_exe().filter(|p| p.exists()) {
            command(exe).spawn()?;
            return Ok(());
        }
        anyhow::bail!("could not find Claude Desktop to launch");
    }
    #[allow(unreachable_code)]
    Ok(())
}
