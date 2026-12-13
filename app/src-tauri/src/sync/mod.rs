//! LAN sync of Claude Code sessions between machines running Claude Switch.
//!
//! Each machine runs a small HTTP endpoint (`POST /rpc`) and advertises it over mDNS
//! (`_claudeswitch._tcp`). Every request and response body is encrypted with a key derived
//! from the shared passphrase. Sync is pull-only: each side periodically asks its peers for
//! a manifest and downloads whatever is newer, so running it on both machines makes it
//! bidirectional.

pub mod crypto;
pub mod sessions;

use crate::store::SyncSettings;
use crate::util::{now_ms, store_dir};
use anyhow::{anyhow, bail, Result};
use crypto::SyncKey;
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use sessions::{Cache, Entry, Index, Roots};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SERVICE_TYPE: &str = "_claudeswitch._tcp.local.";
const PROTOCOL_VERSION: u32 = 1;
pub const PASSPHRASE_KEY: &str = "sync-passphrase";

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PeerStatus {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub last_ok: Option<i64>,
    pub error: Option<String>,
    pub pulled: u64,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub enabled: bool,
    pub has_passphrase: bool,
    pub listening: Option<u16>,
    pub running: bool,
    pub last_run: Option<i64>,
    pub last_error: Option<String>,
    pub peers: Vec<PeerStatus>,
    pub discovered: Vec<String>,
    pub local_files: usize,
    pub total_pulled: u64,
    pub conflicts: u64,
}

#[derive(Debug, Clone)]
struct Discovered {
    name: String,
    addrs: Vec<SocketAddr>,
}

#[derive(Serialize, Deserialize)]
struct Rpc {
    op: String,
    ts: i64,
    from: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    path: String,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    id: String,
    name: String,
    version: u32,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    id: String,
    entries: Vec<Entry>,
}

struct Listener {
    port: u16,
    server: Arc<tiny_http::Server>,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

struct Inner {
    device_id: String,
    projects: std::path::PathBuf,
    backups: std::path::PathBuf,
    discovery: bool,
    bind_ip: &'static str,
    settings: Mutex<SyncSettings>,
    key: Mutex<Option<SyncKey>>,
    cache: Mutex<Cache>,
    index: Mutex<Option<(Instant, Arc<Index>)>>,
    status: Mutex<SyncStatus>,
    discovered: Mutex<HashMap<String, Discovered>>,
    server: Mutex<Option<Listener>>,
    mdns: Mutex<Option<mdns_sd::ServiceDaemon>>,
    trigger: Mutex<bool>,
    trigger_cv: Condvar,
    run_lock: Mutex<()>,
    on_change: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

#[derive(Clone)]
pub struct SyncService(Arc<Inner>);

impl SyncService {
    pub fn new(device_id: String, settings: SyncSettings) -> SyncService {
        Self::with_paths(device_id, settings, sessions::projects_dir(), store_dir().join("sync-backups"), true)
    }

    pub fn with_paths(
        device_id: String,
        settings: SyncSettings,
        projects: std::path::PathBuf,
        backups: std::path::PathBuf,
        discovery: bool,
    ) -> SyncService {
        let svc = SyncService(Arc::new(Inner {
            device_id,
            projects,
            backups,
            discovery,
            bind_ip: if discovery { "0.0.0.0" } else { "127.0.0.1" },
            settings: Mutex::new(settings),
            key: Mutex::new(None),
            cache: Mutex::new(Cache::default()),
            index: Mutex::new(None),
            status: Mutex::new(SyncStatus::default()),
            discovered: Mutex::new(HashMap::new()),
            server: Mutex::new(None),
            mdns: Mutex::new(None),
            trigger: Mutex::new(false),
            trigger_cv: Condvar::new(),
            run_lock: Mutex::new(()),
            on_change: Mutex::new(None),
        }));
        let worker = svc.clone();
        std::thread::Builder::new().name("sync-loop".into()).spawn(move || worker.loop_forever()).ok();
        svc
    }

    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.0.on_change.lock() = Some(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = self.0.on_change.lock().as_ref() {
            f();
        }
    }

    pub fn status(&self) -> SyncStatus {
        let mut s = self.0.status.lock().clone();
        s.discovered = self.0.discovered.lock().values().map(|d| d.name.clone()).collect();
        s
    }

    pub fn trigger(&self) {
        *self.0.trigger.lock() = true;
        self.0.trigger_cv.notify_all();
    }

    /// Apply new settings (and optionally a new passphrase) and restart networking.
    pub fn configure(&self, settings: SyncSettings, passphrase: Option<String>) -> Result<()> {
        if let Some(p) = passphrase {
            if p.is_empty() {
                crate::secrets::delete(PASSPHRASE_KEY)?;
            } else {
                if p.chars().count() < 8 {
                    bail!("Use a passphrase of at least 8 characters.");
                }
                crate::secrets::set(PASSPHRASE_KEY, &p)?;
            }
        }
        *self.0.settings.lock() = settings;
        *self.0.index.lock() = None;
        self.restart()
    }

    pub fn restart(&self) -> Result<()> {
        self.restart_with(crate::secrets::get(PASSPHRASE_KEY).ok().flatten())
    }

    fn restart_with(&self, passphrase: Option<String>) -> Result<()> {
        self.stop();
        let settings = self.0.settings.lock().clone();
        {
            let mut st = self.0.status.lock();
            st.enabled = settings.enabled;
            st.has_passphrase = passphrase.is_some();
            st.listening = None;
            st.last_error = None;
        }
        let result = (|| -> Result<()> {
            if !settings.enabled {
                return Ok(());
            }
            let Some(pass) = passphrase else { bail!("Set a sync passphrase to turn sync on.") };
            *self.0.key.lock() = Some(SyncKey::derive(&pass));
            // Without a listener this computer can still pull from others, so keep going and
            // report the failure instead of turning sync off.
            let listen = self.start_server(settings.port);
            if self.0.discovery {
                if let Err(e) = self.start_mdns(&settings, listen.is_ok()) {
                    // Discovery is optional; manual peers still work.
                    let mut st = self.0.status.lock();
                    if st.last_error.is_none() {
                        st.last_error = Some(format!("Automatic discovery unavailable: {e}"));
                    }
                }
            }
            listen
        })();
        if let Err(e) = &result {
            self.0.status.lock().last_error = Some(e.to_string());
        }
        self.changed();
        self.trigger();
        result
    }

    fn stop(&self) {
        self.stop_server();
        if let Some(d) = self.0.mdns.lock().take() {
            let _ = d.shutdown();
        }
        self.0.discovered.lock().clear();
        *self.0.key.lock() = None;
    }

    // ── server ─────────────────────────────────────────────────────────────

    fn start_server(&self, port: u16) -> Result<()> {
        // The previous listener may still be releasing the port; give it a moment.
        let mut attempt = 0;
        let server = loop {
            match tiny_http::Server::http((self.0.bind_ip, port)) {
                Ok(s) => break Arc::new(s),
                Err(_) if attempt < 15 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => bail!(
                    "Not listening: port {port} is unavailable ({e}). Close whatever else uses it, or pick another port under Advanced on every computer."
                ),
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let svc = self.clone();
        let (srv, flag) = (server.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("sync-server".into()).spawn(move || loop {
            match srv.recv() {
                Ok(req) => {
                    let svc = svc.clone();
                    std::thread::spawn(move || svc.handle(req));
                }
                Err(_) if flag.load(Ordering::SeqCst) => break,
                // A failed accept must not end the server.
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        })?;
        *self.0.server.lock() = Some(Listener { port, server, stop, thread });
        self.0.status.lock().listening = Some(port);
        Ok(())
    }

    fn stop_server(&self) {
        let listener = self.0.server.lock().take();
        let Some(l) = listener else { return };
        l.stop.store(true, Ordering::SeqCst);
        l.server.unblock();
        let _ = l.thread.join();
        // Dropping the last handle makes tiny_http end its accept loop, but it wakes that loop by
        // connecting to the bound address. 0.0.0.0 cannot be connected to on Windows, so the
        // listening socket would stay open forever and the next bind would fail. Wake it here.
        drop(l.server);
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, l.port)), Duration::from_millis(500));
    }

    fn handle(&self, mut req: tiny_http::Request) {
        let reply = |req: tiny_http::Request, code: u16, body: Vec<u8>| {
            let _ = req.respond(tiny_http::Response::from_data(body).with_status_code(code));
        };
        if req.method() != &tiny_http::Method::Post || req.url() != "/rpc" {
            return reply(req, 404, vec![]);
        }
        let mut body = vec![];
        if req.as_reader().take(1 << 20).read_to_end(&mut body).is_err() {
            return reply(req, 400, vec![]);
        }
        let Some(key) = self.0.key.lock().clone() else { return reply(req, 503, vec![]) };
        let Ok(plain) = key.open(&body) else { return reply(req, 401, vec![]) };
        let Ok(rpc) = serde_json::from_slice::<Rpc>(&plain) else { return reply(req, 400, vec![]) };
        if (now_ms() - rpc.ts).abs() > 120_000 || rpc.from == self.0.device_id {
            return reply(req, 401, vec![]);
        }
        let result: Result<Vec<u8>> = (|| match rpc.op.as_str() {
            "hello" => Ok(serde_json::to_vec(&Hello {
                id: self.0.device_id.clone(),
                name: self.0.settings.lock().device_name.clone(),
                version: PROTOCOL_VERSION,
            })?),
            "manifest" => {
                let idx = self.index(Duration::ZERO);
                Ok(serde_json::to_vec(&Manifest { id: self.0.device_id.clone(), entries: idx.entries.clone() })?)
            }
            "file" => {
                let mut idx = self.index(Duration::from_secs(30));
                if idx.lookup(&rpc.cwd, &rpc.path).is_none() {
                    idx = self.index(Duration::ZERO);
                }
                let (e, p) = idx.lookup(&rpc.cwd, &rpc.path).ok_or_else(|| anyhow!("not found"))?;
                sessions::portable_bytes(p, e.jsonl, &self.roots())
            }
            _ => bail!("unknown op"),
        })();
        match result.and_then(|b| key.seal(&b)) {
            Ok(sealed) => reply(req, 200, sealed),
            Err(_) => reply(req, 404, vec![]),
        }
    }

    fn roots(&self) -> Roots {
        Roots::new(&self.0.settings.lock().roots)
    }

    /// Local index, reused if it is younger than `max_age`.
    fn index(&self, max_age: Duration) -> Arc<Index> {
        if let Some((at, idx)) = self.0.index.lock().as_ref() {
            if at.elapsed() < max_age {
                return idx.clone();
            }
        }
        let roots = self.roots();
        let idx = Arc::new(sessions::scan(&self.0.projects, &roots, &mut self.0.cache.lock()));
        *self.0.index.lock() = Some((Instant::now(), idx.clone()));
        idx
    }

    // ── discovery ──────────────────────────────────────────────────────────

    fn start_mdns(&self, settings: &SyncSettings, advertise: bool) -> Result<()> {
        let daemon = mdns_sd::ServiceDaemon::new()?;
        let short: String = self.0.device_id.chars().take(8).collect();
        let props: HashMap<String, String> = [
            ("id".to_string(), self.0.device_id.clone()),
            ("name".to_string(), settings.device_name.clone()),
            ("v".to_string(), PROTOCOL_VERSION.to_string()),
        ]
        .into();
        let info = mdns_sd::ServiceInfo::new(
            SERVICE_TYPE,
            &format!("claude-switch-{short}"),
            &format!("claude-switch-{short}.local."),
            "",
            settings.port,
            props,
        )?
        .enable_addr_auto();
        if advertise {
            daemon.register(info)?;
        }
        let rx = daemon.browse(SERVICE_TYPE)?;
        *self.0.mdns.lock() = Some(daemon);

        let svc = self.clone();
        std::thread::Builder::new()
            .name("sync-mdns".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    match ev {
                        mdns_sd::ServiceEvent::ServiceResolved(r) => {
                            let Some(id) = r.get_property_val_str("id").map(str::to_string) else { continue };
                            if id == svc.0.device_id {
                                continue;
                            }
                            let name = r.get_property_val_str("name").unwrap_or("peer").to_string();
                            let mut addrs: Vec<SocketAddr> = r
                                .get_addresses()
                                .iter()
                                .map(|a| a.to_ip_addr())
                                .filter(|ip| match ip {
                                    std::net::IpAddr::V4(_) => true,
                                    std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
                                })
                                .map(|ip| SocketAddr::new(ip, r.get_port()))
                                .collect();
                            addrs.sort_by_key(|a| !a.is_ipv4());
                            let is_new = !svc.0.discovered.lock().contains_key(r.get_fullname());
                            svc.0.discovered.lock().insert(r.get_fullname().to_string(), Discovered { name, addrs });
                            if is_new {
                                svc.changed();
                                svc.trigger();
                            }
                        }
                        mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                            svc.0.discovered.lock().remove(&fullname);
                            svc.changed();
                        }
                        _ => {}
                    }
                }
            })
            .ok();
        Ok(())
    }

    // ── client ─────────────────────────────────────────────────────────────

    fn loop_forever(&self) {
        loop {
            let interval = Duration::from_secs(self.0.settings.lock().interval_secs.max(15));
            {
                let mut t = self.0.trigger.lock();
                if !*t {
                    self.0.trigger_cv.wait_for(&mut t, interval);
                }
                *t = false;
            }
            self.run_once();
        }
    }

    fn call(agent: &ureq::Agent, key: &SyncKey, addr: &str, rpc: &Rpc) -> Result<Vec<u8>> {
        let body = key.seal(&serde_json::to_vec(rpc)?)?;
        let resp = agent
            .post(&format!("http://{addr}/rpc"))
            .set("Content-Type", "application/octet-stream")
            .send_bytes(&body)
            .map_err(|e| match e {
                ureq::Error::Status(401, _) => anyhow!("peer rejected us: sync passphrases differ"),
                ureq::Error::Status(c, _) => anyhow!("peer answered HTTP {c}"),
                ureq::Error::Transport(t) => {
                    let msg = t.to_string();
                    if msg.contains("timed out") {
                        anyhow!("no answer from {addr} — check the address, that Claude Switch is running there with sync on, and that its firewall allows Claude Switch")
                    } else if msg.contains("refused") {
                        anyhow!("{addr} is reachable but nothing is listening — is sync on there, and on the same port?")
                    } else {
                        anyhow!("{msg}")
                    }
                }
            })?;
        let mut buf = vec![];
        resp.into_reader().take(512 << 20).read_to_end(&mut buf)?;
        key.open(&buf)
    }

    fn rpc(&self, op: &str, cwd: &str, path: &str) -> Rpc {
        Rpc { op: op.into(), ts: now_ms(), from: self.0.device_id.clone(), cwd: cwd.into(), path: path.into() }
    }

    pub fn run_once(&self) {
        let Some(_g) = self.0.run_lock.try_lock() else { return };
        self.run_locked();
    }

    fn run_locked(&self) {
        let settings = self.0.settings.lock().clone();
        let Some(key) = self.0.key.lock().clone() else { return };
        if !settings.enabled {
            return;
        }
        self.0.status.lock().running = true;
        self.changed();

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(120))
            .build();
        let mut candidates: Vec<(String, Vec<String>)> = self
            .0
            .discovered
            .lock()
            .values()
            .map(|d| (d.name.clone(), d.addrs.iter().map(|a| a.to_string()).collect()))
            .collect();
        for p in &settings.peers {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            let addr = if p.contains(':') && !p.starts_with('[') && p.matches(':').count() == 1 {
                p.to_string()
            } else {
                format!("{p}:{}", settings.port)
            };
            candidates.push((p.to_string(), vec![addr]));
        }

        let roots = self.roots();
        let backups = self.0.backups.join(chrono::Local::now().format("%Y%m%d-%H%M%S").to_string());
        let mut seen: HashSet<String> = HashSet::new();
        let mut peers: Vec<PeerStatus> = vec![];
        let mut pulled_total = 0;
        let mut conflicts = 0;

        for (label, addrs) in candidates {
            let mut ps = PeerStatus { name: label.clone(), ..Default::default() };
            let mut hello: Option<(String, Hello)> = None;
            let mut last_err = None;
            for a in &addrs {
                match Self::call(&agent, &key, a, &self.rpc("hello", "", "")).and_then(|b| Ok(serde_json::from_slice::<Hello>(&b)?)) {
                    Ok(h) => {
                        hello = Some((a.clone(), h));
                        break;
                    }
                    Err(e) => last_err = Some(e.to_string()),
                }
            }
            let Some((addr, h)) = hello else {
                ps.addr = addrs.first().cloned().unwrap_or_default();
                ps.error = last_err;
                peers.push(ps);
                continue;
            };
            if h.id == self.0.device_id || !seen.insert(h.id.clone()) {
                continue;
            }
            ps.id = h.id.clone();
            ps.name = h.name.clone();
            ps.addr = addr.clone();
            let outcome = (|| -> Result<sessions::ApplyStats> {
                let m: Manifest = serde_json::from_slice(&Self::call(&agent, &key, &addr, &self.rpc("manifest", "", ""))?)?;
                *self.0.index.lock() = None;
                let local = self.index(Duration::ZERO);
                let fetch = |e: &Entry| Self::call(&agent, &key, &addr, &self.rpc("file", &e.cwd, &e.path));
                sessions::apply(&self.0.projects, &m.entries, &local, &roots, &backups, &fetch)
            })();
            match outcome {
                Ok(stats) => {
                    ps.last_ok = Some(now_ms());
                    ps.pulled = stats.pulled;
                    if stats.failed > 0 {
                        ps.error = Some(format!("{} file(s) could not be copied; will retry", stats.failed));
                    }
                    pulled_total += stats.pulled;
                    conflicts += stats.conflicts;
                }
                Err(e) => ps.error = Some(e.to_string()),
            }
            peers.push(ps);
        }

        let local_files = self.index(Duration::from_secs(5)).entries.len();
        {
            let mut st = self.0.status.lock();
            st.running = false;
            st.last_run = Some(now_ms());
            st.peers = peers;
            st.local_files = local_files;
            st.total_pulled += pulled_total;
            st.conflicts += conflicts;
        }
        self.changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Root;
    use std::fs;
    use std::path::Path;

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn age(p: &Path, secs: i64) {
        let t = filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - secs, 0);
        filetime::set_file_mtime(p, t).unwrap();
    }

    fn device(id: &str, base: &Path, port: u16, peer: u16, root: &str) -> SyncService {
        let settings = SyncSettings {
            enabled: true,
            port,
            device_name: id.into(),
            peers: vec![format!("127.0.0.1:{peer}")],
            roots: vec![Root { name: "code".into(), path: root.into() }],
            interval_secs: 3600,
        };
        SyncService::with_paths(id.into(), settings, base.join("projects"), base.join("backups"), false)
    }

    fn run(svc: &SyncService) {
        let _g = svc.0.run_lock.lock();
        svc.run_locked();
    }

    #[test]
    fn two_devices_sync_over_localhost() {
        let base = std::env::temp_dir().join(format!("cs-sync-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (mac, win) = (base.join("mac"), base.join("win"));

        // A Mac session inside the shared root, one outside it, and a subagent transcript.
        let mac_proj = mac.join("projects/-Users-me-code-app");
        fs::create_dir_all(mac_proj.join("s1/subagents")).unwrap();
        let l1 = r#"{"cwd":"/Users/me/code/app","sessionId":"s1","n":1}"#;
        let l2 = r#"{"cwd":"/Users/me/code/app","sessionId":"s1","n":2}"#;
        fs::write(mac_proj.join("s1.jsonl"), format!("{l1}\n{l2}\n")).unwrap();
        fs::write(mac_proj.join("s1/subagents/agent-1.jsonl"), format!("{l1}\n")).unwrap();
        let private = mac.join("projects/-tmp-scratch");
        fs::create_dir_all(&private).unwrap();
        fs::write(private.join("s2.jsonl"), "{\"cwd\":\"/tmp/scratch\"}\n").unwrap();
        age(&mac_proj.join("s1.jsonl"), 120);
        fs::create_dir_all(win.join("projects")).unwrap();

        let (pa, pb) = (free_port(), free_port());
        let a = device("dev-mac", &mac, pa, pb, "/Users/me/code");
        let b = device("dev-win", &win, pb, pa, "D:\\code");
        a.restart_with(Some("shared secret 123".into())).unwrap();
        b.restart_with(Some("shared secret 123".into())).unwrap();

        // Windows pulls from Mac.
        run(&b);
        let st = b.status();
        assert!(st.peers.iter().all(|p| p.error.is_none()), "{:?}", st.peers);
        let sep = std::path::MAIN_SEPARATOR;
        let win_cwd = format!("D:\\code{sep}app");
        let win_dir = win.join("projects").join(sessions::encode_project_dir(&win_cwd));
        let got = fs::read_to_string(win_dir.join("s1.jsonl")).unwrap();
        assert_eq!(got.lines().count(), 2);
        assert!(got.contains(&serde_json::to_string(&win_cwd).unwrap()), "{got}");
        assert!(win_dir.join("s1/subagents/agent-1.jsonl").exists());
        assert!(!win.join("projects/-tmp-scratch").exists(), "session outside roots must stay local");

        // Continue the conversation on Windows, then the Mac pulls it back.
        let l3 = format!("{{\"cwd\":{},\"sessionId\":\"s1\",\"n\":3}}", serde_json::to_string(&win_cwd).unwrap());
        fs::write(win_dir.join("s1.jsonl"), format!("{got}{l3}\n")).unwrap();
        age(&win_dir.join("s1.jsonl"), 30);
        run(&a);
        let back = fs::read_to_string(mac_proj.join("s1.jsonl")).unwrap();
        assert_eq!(back, format!("{l1}\n{l2}\n{{\"cwd\":\"/Users/me/code/app\",\"sessionId\":\"s1\",\"n\":3}}\n"));
        assert!(!mac.join("backups").exists(), "a clean append must not create a conflict backup");

        // Nothing left to do: a second round transfers nothing.
        run(&b);
        assert_eq!(b.status().peers[0].pulled, 0);

        // A device with another passphrase is refused.
        let pc = free_port();
        let c = device("dev-other", &base.join("other"), pc, pa, "/x");
        c.restart_with(Some("different secret".into())).unwrap();
        run(&c);
        let err = c.status().peers[0].error.clone().unwrap_or_default();
        assert!(err.contains("passphrases differ"), "{err}");

        // Saving settings restarts the listener on the same port; it must come back.
        a.restart_with(Some("shared secret 123".into())).unwrap();
        a.restart_with(Some("shared secret 123".into())).unwrap();
        assert_eq!(a.status().listening, Some(pa));
        run(&b);
        assert!(b.status().peers.iter().all(|p| p.error.is_none()), "{:?}", b.status().peers);

        a.stop();
        b.stop();
        c.stop();
        let _ = fs::remove_dir_all(&base);
    }
}
