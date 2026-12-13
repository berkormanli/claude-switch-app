//! Local view of `~/.claude/projects` in a machine-independent ("portable") form.
//!
//! Claude Code stores each session as `projects/<encoded cwd>/<session>.jsonl`, where the
//! directory name is the working directory with every non-alphanumeric character replaced
//! by `-`, and every line carries a `"cwd"` field. Paths differ between macOS and Windows,
//! so both sides translate them through named roots: `/Users/me/code/app` with root
//! `code = /Users/me/code` becomes `@code/app`, which the Windows side maps back to e.g.
//! `D:\code\app`.

use crate::store::Root;
use crate::util::{home, mtime_ms, now_ms, write_atomic};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn projects_dir() -> PathBuf {
    home().join(".claude").join("projects")
}

/// Same encoding Claude Code uses for project directory names.
pub fn encode_project_dir(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

// ── path roots ────────────────────────────────────────────────────────────

pub struct Roots(Vec<(String, String)>);

fn norm(p: &str) -> String {
    let mut s = p.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

impl Roots {
    pub fn new(roots: &[Root]) -> Roots {
        let mut v: Vec<(String, String)> = roots
            .iter()
            .filter(|r| !r.name.trim().is_empty() && !r.path.trim().is_empty())
            .map(|r| (r.name.trim().to_string(), r.path.trim().to_string()))
            .collect();
        // Longest path first so the most specific root wins.
        v.sort_by_key(|(_, p)| std::cmp::Reverse(norm(p).len()));
        Roots(v)
    }

    pub fn to_portable(&self, local: &str) -> Option<String> {
        let nl = norm(local);
        let original = local.replace('\\', "/");
        for (name, path) in &self.0 {
            let np = norm(path);
            if nl == np {
                return Some(format!("@{name}"));
            }
            if nl.starts_with(&format!("{np}/")) {
                // Keep the original casing of the relative part.
                let rel = original.get(np.len() + 1..).unwrap_or(&nl[np.len() + 1..]).trim_end_matches('/');
                return Some(format!("@{name}/{rel}"));
            }
        }
        None
    }

    pub fn to_local(&self, portable: &str) -> Option<String> {
        let rest = portable.strip_prefix('@')?;
        let (name, rel) = match rest.split_once('/') {
            Some((n, r)) => (n, Some(r)),
            None => (rest, None),
        };
        let (_, base) = self.0.iter().find(|(n, _)| n == name)?;
        // Use the separator the root itself is written with, so a path is never mixed.
        let sep = if base.contains('\\') || base.as_bytes().get(1) == Some(&b':') {
            "\\".to_string()
        } else if base.contains('/') {
            "/".to_string()
        } else {
            std::path::MAIN_SEPARATOR.to_string()
        };
        let mut out = base.trim_end_matches(['/', '\\']).to_string();
        if let Some(rel) = rel {
            if rel.split('/').any(|c| c == "..") {
                return None;
            }
            out.push_str(&sep);
            out.push_str(&rel.replace('/', &sep));
        }
        Some(out)
    }
}

// ── jsonl rewriting ───────────────────────────────────────────────────────

const CWD_PAT: &str = "\"cwd\":\"";

/// Rewrite every `"cwd":"<path>"` token in a line through `map`, leaving everything else
/// byte-for-byte unchanged.
fn rewrite_line<'a>(line: &'a str, map: &dyn Fn(&str) -> Option<String>) -> Cow<'a, str> {
    if !line.contains(CWD_PAT) {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len() + 16);
    let mut rest = line;
    while let Some(i) = rest.find(CWD_PAT) {
        let tok_start = i + CWD_PAT.len() - 1; // the opening quote of the value
        out.push_str(&rest[..tok_start]);
        let bytes = rest.as_bytes();
        let mut j = tok_start + 1;
        let mut esc = false;
        while j < bytes.len() {
            if esc {
                esc = false;
            } else if bytes[j] == b'\\' {
                esc = true;
            } else if bytes[j] == b'"' {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() {
            out.push_str(&rest[tok_start..]);
            return Cow::Owned(out);
        }
        let tok = &rest[tok_start..=j];
        match serde_json::from_str::<String>(tok).ok().and_then(|s| map(&s)) {
            Some(n) => out.push_str(&serde_json::to_string(&n).unwrap_or_else(|_| tok.to_string())),
            None => out.push_str(tok),
        }
        rest = &rest[j + 1..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

pub fn rewrite_jsonl(data: &[u8], map: &dyn Fn(&str) -> Option<String>) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(data) else { return data.to_vec() };
    if !text.contains(CWD_PAT) {
        return data.to_vec();
    }
    let mut out = String::with_capacity(text.len() + 256);
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&rewrite_line(line, map));
    }
    out.into_bytes()
}

fn first_cwd(text: &str) -> Option<String> {
    let i = text.find(CWD_PAT)?;
    let start = i + CWD_PAT.len() - 1;
    let bytes = text.as_bytes();
    let mut j = start + 1;
    let mut esc = false;
    while j < bytes.len() {
        if esc {
            esc = false;
        } else if bytes[j] == b'\\' {
            esc = true;
        } else if bytes[j] == b'"' {
            return serde_json::from_str(&text[start..=j]).ok();
        }
        j += 1;
    }
    None
}

// ── index ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Portable project working directory, e.g. `@home/code/app`.
    pub cwd: String,
    /// Path inside the project directory, `/`-separated.
    pub path: String,
    pub jsonl: bool,
    pub lines: u64,
    /// SHA-256 of the portable form of the content.
    pub hash: String,
    pub mtime: i64,
    pub size: u64,
}

#[derive(Default)]
pub struct Cache {
    files: HashMap<PathBuf, (u64, i64, String, u64)>,
    project_cwd: HashMap<PathBuf, String>,
}

pub struct Index {
    pub entries: Vec<Entry>,
    /// (portable cwd, rel path) -> absolute local path
    pub files: HashMap<(String, String), PathBuf>,
    /// portable cwd -> local project directory
    pub project_dirs: HashMap<String, PathBuf>,
}

impl Index {
    pub fn lookup(&self, cwd: &str, path: &str) -> Option<(&Entry, &PathBuf)> {
        let p = self.files.get(&(cwd.to_string(), path.to_string()))?;
        let e = self.entries.iter().find(|e| e.cwd == cwd && e.path == path)?;
        Some((e, p))
    }
}

fn project_cwd(dir: &Path) -> Option<String> {
    let name = dir.file_name()?.to_string_lossy().to_string();
    let mut found: Vec<String> = vec![];
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let mut buf = vec![0u8; 256 * 1024];
        let n = fs::File::open(&p).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
        buf.truncate(n);
        if let Some(cwd) = first_cwd(&String::from_utf8_lossy(&buf)) {
            if encode_project_dir(&cwd) == name {
                return Some(cwd);
            }
            found.push(cwd);
        }
    }
    found.into_iter().next()
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&p, base, out);
        } else if ft.is_file() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".cs-tmp") || name.starts_with('.') {
                continue;
            }
            if let Ok(rel) = p.strip_prefix(base) {
                let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                out.push((p, rel));
            }
        }
    }
}

pub fn portable_bytes(path: &Path, jsonl: bool, roots: &Roots) -> Result<Vec<u8>> {
    let data = fs::read(path)?;
    Ok(if jsonl { rewrite_jsonl(&data, &|c| roots.to_portable(c)) } else { data })
}

pub fn scan(projects: &Path, roots: &Roots, cache: &mut Cache) -> Index {
    let mut idx = Index { entries: vec![], files: HashMap::new(), project_dirs: HashMap::new() };
    let Ok(rd) = fs::read_dir(projects) else { return idx };
    for d in rd.flatten() {
        let dir = d.path();
        if !dir.is_dir() {
            continue;
        }
        let cwd = match cache.project_cwd.get(&dir) {
            Some(c) => c.clone(),
            None => match project_cwd(&dir) {
                Some(c) => {
                    cache.project_cwd.insert(dir.clone(), c.clone());
                    c
                }
                None => continue,
            },
        };
        let Some(pcwd) = roots.to_portable(&cwd) else { continue };
        idx.project_dirs.insert(pcwd.clone(), dir.clone());
        let mut files = vec![];
        walk(&dir, &dir, &mut files);
        for (abs, rel) in files {
            let Ok(meta) = fs::metadata(&abs) else { continue };
            let size = meta.len();
            let mtime = mtime_ms(&meta);
            let jsonl = rel.ends_with(".jsonl");
            let (hash, lines) = match cache.files.get(&abs) {
                Some((s, m, h, l)) if *s == size && *m == mtime => (h.clone(), *l),
                _ => {
                    let Ok(bytes) = portable_bytes(&abs, jsonl, roots) else { continue };
                    let h = hex::encode(Sha256::digest(&bytes));
                    let l = bytes.iter().filter(|b| **b == b'\n').count() as u64;
                    cache.files.insert(abs.clone(), (size, mtime, h.clone(), l));
                    (h, l)
                }
            };
            idx.files.insert((pcwd.clone(), rel.clone()), abs);
            idx.entries.push(Entry { cwd: pcwd.clone(), path: rel, jsonl, lines, hash, mtime, size });
        }
    }
    idx
}

// ── applying a peer's state ───────────────────────────────────────────────

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyStats {
    pub pulled: u64,
    pub conflicts: u64,
    pub skipped_unmapped: u64,
    /// Files that failed to download or changed while downloading; retried next round.
    pub failed: u64,
}

fn valid_rel(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && path.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

enum Action {
    Skip,
    Take { backup: bool },
}

fn decide(remote: &Entry, local: Option<&Entry>, local_portable: impl FnOnce() -> Option<Vec<u8>>, remote_bytes: &[u8]) -> Action {
    let Some(l) = local else { return Action::Take { backup: false } };
    if remote.jsonl {
        if remote.lines > l.lines {
            // Usually the peer simply has more of the same conversation.
            let prefix = local_portable().map(|lb| remote_bytes.starts_with(&lb)).unwrap_or(false);
            Action::Take { backup: !prefix }
        } else if remote.lines == l.lines && remote.mtime > l.mtime {
            Action::Take { backup: true }
        } else {
            Action::Skip
        }
    } else if remote.mtime > l.mtime + 1000 {
        Action::Take { backup: false }
    } else {
        Action::Skip
    }
}

/// Pull everything the peer has that is newer than ours.
pub fn apply(
    projects: &Path,
    remote: &[Entry],
    local: &Index,
    roots: &Roots,
    backup_dir: &Path,
    fetch: &dyn Fn(&Entry) -> Result<Vec<u8>>,
) -> Result<ApplyStats> {
    let mut stats = ApplyStats::default();
    let now = now_ms();
    for e in remote {
        if !valid_rel(&e.path) {
            continue;
        }
        let Some(local_cwd) = roots.to_local(&e.cwd) else {
            stats.skipped_unmapped += 1;
            continue;
        };
        let existing = local.lookup(&e.cwd, &e.path);
        if let Some((l, _)) = existing {
            if l.hash == e.hash {
                continue;
            }
            // Don't touch files Claude is writing right now.
            if now - l.mtime < 15_000 {
                continue;
            }
            // Cheap pre-check so we only download when we might take it.
            let maybe = if e.jsonl { e.lines > l.lines || (e.lines == l.lines && e.mtime > l.mtime) } else { e.mtime > l.mtime + 1000 };
            if !maybe {
                continue;
            }
        }
        let dir = local
            .project_dirs
            .get(&e.cwd)
            .cloned()
            .unwrap_or_else(|| projects.join(encode_project_dir(&local_cwd)));
        let target = e.path.split('/').fold(dir.clone(), |p, c| p.join(c));

        let bytes = match fetch(e) {
            Ok(b) if hex::encode(Sha256::digest(&b)) == e.hash => b,
            _ => {
                stats.failed += 1;
                continue;
            }
        };
        let action = decide(
            e,
            existing.map(|(l, _)| l),
            || existing.and_then(|(_, p)| portable_bytes(p, e.jsonl, roots).ok()),
            &bytes,
        );
        let Action::Take { backup } = action else { continue };
        if backup {
            if let Some((_, p)) = existing {
                let dest = backup_dir.join(dir.file_name().unwrap_or_default()).join(&e.path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(p, &dest)?;
                stats.conflicts += 1;
            }
        }
        let content = if e.jsonl { rewrite_jsonl(&bytes, &|c| roots.to_local(c)) } else { bytes };
        write_atomic(&target, &content)?;
        let ft = filetime::FileTime::from_unix_time(e.mtime.div_euclid(1000), (e.mtime.rem_euclid(1000) * 1_000_000) as u32);
        let _ = filetime::set_file_mtime(&target, ft);
        stats.pulled += 1;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots_mac() -> Roots {
        Roots::new(&[
            Root { name: "home".into(), path: "/Users/me".into() },
            Root { name: "code".into(), path: "/Users/me/Desktop/code".into() },
        ])
    }

    #[test]
    fn portable_roundtrip() {
        let r = roots_mac();
        assert_eq!(r.to_portable("/Users/me/Desktop/code/app").as_deref(), Some("@code/app"));
        assert_eq!(r.to_portable("/Users/me/notes").as_deref(), Some("@home/notes"));
        assert_eq!(r.to_portable("/Users/me").as_deref(), Some("@home"));
        assert_eq!(r.to_portable("/Users/meow/x"), None);
        assert_eq!(r.to_portable("/tmp/x"), None);
        assert_eq!(r.to_local("@code/app").as_deref(), Some("/Users/me/Desktop/code/app"));
        assert_eq!(r.to_local("@code/../etc"), None);
        assert_eq!(r.to_local("@nope/x"), None);
    }

    #[test]
    fn encode_matches_claude_code() {
        assert_eq!(encode_project_dir("/Users/me/Desktop/gitlab-repos/.council/x"), "-Users-me-Desktop-gitlab-repos--council-x");
        assert_eq!(encode_project_dir("C:\\Users\\Me\\code\\app"), "C--Users-Me-code-app");
    }

    #[test]
    fn rewrite_only_cwd_tokens() {
        let r = roots_mac();
        let line = r#"{"parentUuid":null,"cwd":"/Users/me/Desktop/code/app","message":{"content":"cd \"cwd\":\"/Users/me\" ok"},"x":1.50}"#;
        let out = rewrite_jsonl(line.as_bytes(), &|c| r.to_portable(c));
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s, r#"{"parentUuid":null,"cwd":"@code/app","message":{"content":"cd \"cwd\":\"/Users/me\" ok"},"x":1.50}"#);

        let win = Roots::new(&[Root { name: "code".into(), path: "D:\\work\\code".into() }]);
        let back = rewrite_jsonl(s.as_bytes(), &|c| win.to_local(c));
        let back = String::from_utf8(back).unwrap();
        assert!(back.contains(r#""cwd":"D:\\work\\code\\app""#), "{back}");
    }

    #[test]
    fn decide_prefers_longer_transcript() {
        let mk = |lines, mtime| Entry { cwd: "@h".into(), path: "a.jsonl".into(), jsonl: true, lines, hash: String::new(), mtime, size: 0 };
        let local = mk(2, 100);
        // Remote extends local: take without backup.
        match decide(&mk(3, 50), Some(&local), || Some(b"a\nb\n".to_vec()), b"a\nb\nc\n") {
            Action::Take { backup } => assert!(!backup),
            _ => panic!(),
        }
        // Diverged and longer: take with backup.
        match decide(&mk(3, 50), Some(&local), || Some(b"a\nX\n".to_vec()), b"a\nb\nc\n") {
            Action::Take { backup } => assert!(backup),
            _ => panic!(),
        }
        // Shorter: leave it, the peer will pull ours.
        assert!(matches!(decide(&mk(1, 500), Some(&local), || None, b""), Action::Skip));
    }
}

#[cfg(test)]
mod perf {
    use super::*;
    /// Read-only scan of the real ~/.claude/projects: `cargo test --release scan_real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn scan_real_projects() {
        let roots = Roots::new(&[Root { name: "home".into(), path: home().to_string_lossy().to_string() }]);
        let mut cache = Cache::default();
        let t = std::time::Instant::now();
        let idx = scan(&projects_dir(), &roots, &mut cache);
        let first = t.elapsed();
        let t = std::time::Instant::now();
        let idx2 = scan(&projects_dir(), &roots, &mut cache);
        let bytes: u64 = idx.entries.iter().map(|e| e.size).sum();
        println!(
            "projects={} files={} MB={} first_scan={:?} rescan={:?}",
            idx.project_dirs.len(),
            idx.entries.len(),
            bytes / 1_000_000,
            first,
            t.elapsed()
        );
        assert_eq!(idx.entries.len(), idx2.entries.len());
    }
}
