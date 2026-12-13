# Claude Switch GUI

A menu bar app (macOS) / tray app (Windows) for switching Claude accounts with one click,
plus LAN sync of Claude Code sessions between your computers.

## What it does

**Menu**

- Your accounts, current one first (checked). Click another one to switch.
- **Add Account…** opens a window that signs Claude Desktop out, restarts it on the sign-in
  screen, and optionally runs `claude auth login` for the CLI.
- **Manage Accounts…** to rename or remove saved accounts.
- Sync status, **Sync Now**, **Sync Settings…**, **Open at Login**.

**Switching** (both Claude Desktop and the Claude Code CLI):

1. Quits Claude Desktop (gracefully, force after a timeout).
2. Saves the live login of the current account:
   - Desktop: `Cookies`, `Local Storage`, `Session Storage`, `IndexedDB`, `WebStorage` and the
     `oauth:*`, `lastKnownAccountUuid`, `lastActiveOrgUuid` keys of Claude's `config.json`.
     Settings, extensions, VM bundles and Code-tab sessions are untouched.
   - CLI: only the `claudeAiOauth` entry of the "Claude Code-credentials" Keychain item
     (`~/.claude/.credentials.json` on Windows) plus `oauthAccount` in `~/.claude.json`.
     MCP server logins stay shared.
3. Restores the target account's saved login and reopens Claude Desktop.
   An account with no saved Desktop login opens on the sign-in screen; one with no saved CLI
   login leaves the CLI as it was.

Saved logins live in `~/Library/Application Support/ClaudeSwitch` (`%APPDATA%\ClaudeSwitch`).
CLI tokens are stored in the login Keychain on macOS and DPAPI-encrypted on Windows. Desktop
cookies and tokens are already encrypted by Claude with a per-machine key, so saved accounts
only work on the computer they were saved on: add your accounts once on each machine.

**Sync** (`~/.claude/projects`, i.e. what `claude --resume` / `/resume` shows):

- Each machine listens on TCP 47813 and announces itself over mDNS (`_claudeswitch._tcp`).
  You can also type the other machine's address if discovery is blocked.
- All traffic is encrypted and authenticated (ChaCha20-Poly1305, key from your passphrase).
  Both computers must use the same passphrase.
- Paths are matched through named **folders**: e.g. `code` = `/Users/me/code` on the Mac and
  `D:\code` on Windows. `cwd` fields inside transcripts are rewritten for each machine.
  Sessions outside any named folder stay local.
- Pull-based, every 60 s and on **Sync Now**. A transcript that is longer on the other machine
  is taken; if both sides changed the same session differently, the longer one wins and the
  other copy is kept in `ClaudeSwitch/sync-backups/`. Files written in the last 15 s are left
  alone.

## Build

Requires Rust (stable) and Node 18+.

```bash
cd app
npm install
npx tauri build            # macOS: .app + .dmg, Windows: NSIS installer
npx tauri dev              # run in development
cd src-tauri && cargo test # unit + end-to-end sync tests
```

Windows installers must be built on Windows (or by the GitHub Actions workflow in
`.github/workflows/gui.yml`, which builds both platforms on every push and keeps the
installers as run artifacts).

## Releases

Pushing a version tag publishes a GitHub Release with the Windows installer and the macOS
`.dmg` (`.github/workflows/release.yml`). The script sets the version in `tauri.conf.json`,
`Cargo.toml` and `package.json`, commits it and creates the tag:

```bash
app/scripts/release.sh 0.2.0
git push origin HEAD v0.2.0
```

The release job stops if the tag does not match the app version. The installers are not
code-signed, so Windows SmartScreen and macOS Gatekeeper warn on first launch; the release
notes say how to get past that.

## Notes

- First Windows launch shows a firewall prompt for the sync port; allow it on private networks.
- Switching restarts Claude Desktop, which stops anything running in it (including Code-tab
  sessions). Terminal `claude` sessions already running keep their old account until restarted.
- Claude Desktop's storage layout is internal to the app; if an update changes it, switching
  may need adjusting (`src-tauri/src/desktop.rs`).
