<div align="center">

# Claude Switch

**Switch Claude accounts from the menu bar, and keep Claude Code sessions in sync between your Mac and Windows PC.**

[![Latest release](https://img.shields.io/github/v/release/berkormanli/claude-switch-app)](https://github.com/berkormanli/claude-switch-app/releases/latest)
![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)
[![macOS](https://img.shields.io/badge/macOS-menu%20bar-brightgreen.svg)](https://github.com/berkormanli/claude-switch-app/releases/latest)
[![Windows](https://img.shields.io/badge/Windows-tray-brightgreen.svg)](https://github.com/berkormanli/claude-switch-app/releases/latest)

<img src="docs/screenshots/menu.png" alt="The Claude Switch menu in the macOS menu bar, listing three accounts" width="300">

</div>

---

Claude Desktop and Claude Code each hold one login at a time. If you have a work account and a personal one, changing between them means signing out and back in, in both places. Claude Switch keeps every account you sign in with and moves Claude to another one with a click.

It is a small desktop app: a **menu bar app on macOS** and a **tray app on Windows**.

## What it does

- **Switch accounts in one click.** Pick an account in the menu. Claude Desktop quits, comes back signed in as that account, and the Claude Code CLI (`claude` in your terminal) switches with it.
- **Add an account by signing in.** *Add Account…* saves the account you are on, opens Claude Desktop's sign-in screen, and waits for you to sign in. Optionally it runs `claude auth login` so the CLI gets the same account. Cancel at any point and you are back where you started.
- **Sync Claude Code sessions between computers.** With sync on, your Mac and your PC share `~/.claude/projects` over the local network, so `/resume` on either one finds the conversations you had on the other, with their folder paths translated between macOS and Windows.

## Screenshots

| Accounts | Adding an account | Syncing sessions |
|---|---|---|
| <img src="docs/screenshots/accounts.png" alt="The accounts window with three saved accounts" width="280"> | <img src="docs/screenshots/add.png" alt="Add Account: Claude Desktop and the CLI both signed in to the new account" width="280"> | <img src="docs/screenshots/sync.png" alt="Sync settings with another computer found on the network" width="280"> |

The screenshots use made-up demo accounts.

## Download

Get the latest version from [Releases](https://github.com/berkormanli/claude-switch-app/releases/latest):

| Platform | File |
|---|---|
| Windows 10/11 (x64) | `Claude.Switch_<version>_x64-setup.exe` |
| macOS (Apple silicon) | `Claude.Switch_<version>_aarch64.dmg` |

The builds are not code-signed, so the first launch shows a warning:

- **Windows:** SmartScreen says "Windows protected your PC". Choose **More info → Run anyway**.
- **macOS:** copy the app to Applications. If macOS says it is damaged or can't be opened, run this once:

  ```bash
  xattr -dr com.apple.quarantine "/Applications/Claude Switch.app"
  ```

## Using it

1. Start Claude Switch. Its icon appears in the menu bar (macOS) or the notification area (Windows), and the account you are signed in with now is listed.
2. Choose **Add Account…**, then **Sign Out and Restart Claude**. Sign in to Claude Desktop with the other account. If you use the CLI, click **Sign In to CLI** and approve it in the browser. Give the account a name and click **Finish**.
3. From then on, pick an account in the menu to switch. Claude Desktop restarts on its own.

**Manage Accounts…** opens the same window to rename or remove accounts. **Open at Login** starts Claude Switch with your computer.

### Syncing sessions between a Mac and a PC

1. On both computers, open **Sync Settings…**, turn on **Sync with other computers**, and enter the **same passphrase** (8+ characters).
2. Under **Folders**, give the folder that holds your projects the same name on each computer, for example `code` → `/Users/you/code` on the Mac and `code` → `D:\code` on Windows. Sessions in folders outside these stay on that computer.
3. Click **Save**. The computers find each other automatically on the same network (or add the other one's address under **Advanced**) and sync every minute.

On Windows, allow Claude Switch through the firewall on **private networks** when asked, and make sure the network is set to Private.

## How it works

- **Switching** quits Claude Desktop, saves its login (cookies, web storage and the account keys in its `config.json`) for the account you are leaving, puts back the saved login of the account you picked, and starts Claude Desktop again. The CLI login (`~/.claude/.credentials.json` on Windows, the Keychain on macOS) is swapped at the same time. Other Claude settings, extensions and Code-tab sessions are left alone.
- **Logins stay on your computer.** CLI tokens are kept in the macOS Keychain or protected with Windows DPAPI. Claude Desktop's saved logins stay encrypted with its own per-computer key, so they only work on the computer they came from. Nothing is sent anywhere.
- **Sync** sends only Claude Code session files (`~/.claude/projects`), never logins. Each computer runs a small server on TCP port 47813 and announces itself with Bonjour/mDNS. Everything it sends is encrypted with a key made from your passphrase, and a computer without the same passphrase is refused. A conversation continued on both computers keeps the longer copy, and the other one is backed up first.

## Build from source

Requires Rust (stable) and Node 18+.

```bash
cd app
npm install
npx tauri build            # macOS: .app + .dmg, Windows: NSIS installer
```

More detail, including tests and how releases are published, is in [app/README.md](app/README.md).

---

## Command-line tool (`claude-switch`)

This repository started as a fork of [SaschaHeyer/claude-switch](https://github.com/SaschaHeyer/claude-switch), a command-line tool that runs Claude Code with separate profiles side by side. It is still here, unchanged, and works independently of the desktop app.

<div align="center">
<img src="usage.png" alt="claude-switch interactive menu" width="600">
</div>

### The Problem

Claude Code stores one login per machine. If you have a **work account** (Team/Enterprise) and a **personal account** (Pro/Max), you have to `/logout` and `/login` every time you switch. That gets old fast.

### The Fix

```bash
claude-switch work        # launches Claude with your work account
claude-switch personal    # launches Claude with your personal account
```

That's it. Both can run in separate terminals, simultaneously.

---

### Install

```bash
curl -fsSL https://raw.githubusercontent.com/SaschaHeyer/claude-switch/main/install.sh | sh
```

Or with Homebrew:

```bash
brew install gum  # required dependency
curl -fsSL https://raw.githubusercontent.com/SaschaHeyer/claude-switch/main/install.sh | sh
```

<details>
<summary><strong>Manual install</strong></summary>

```bash
# Download
curl -fsSL https://raw.githubusercontent.com/SaschaHeyer/claude-switch/main/claude-switch \
  -o ~/.local/bin/claude-switch

# Make executable
chmod +x ~/.local/bin/claude-switch

# Install gum for interactive UI
brew install gum
```

</details>

<details>
<summary><strong>Uninstall</strong></summary>

```bash
curl -fsSL https://raw.githubusercontent.com/SaschaHeyer/claude-switch/main/install.sh | sh -s -- uninstall
```

</details>

---

### Quick Start

#### 1. Create profiles

```bash
claude-switch create work
claude-switch create personal
```

#### 2. Launch Claude with a profile

```bash
claude-switch work
```

Claude opens with that profile's account. On first launch, it'll ask you to log in — you only do this once per profile.

`create` also adds a `claude-<name>` shortcut (e.g. `claude-work`) to your shell: an alias in `~/.zshrc` for zsh, and a function in `~/.config/fish/functions/` for fish. `delete` removes it again.

#### 3. Run both side by side

Open two terminals:

```
Terminal 1                    Terminal 2
$ claude-switch work          $ claude-switch personal
```

Each runs with its own OAuth session, history, and usage tracking. Your skills, settings, and CLAUDE.md are shared across all profiles.

---

### Commands

| Command | Description |
|---------|-------------|
| `claude-switch <name>` | Launch Claude with that profile |
| `claude-switch create [name]` | Create a new profile |
| `claude-switch list` | Show all profiles and login status |
| `claude-switch delete [name]` | Delete a profile |
| `claude-switch sync` | Sync project sessions across all profiles |
| `claude-switch` | Interactive menu |
| `claude-switch help` | Show help |

---

### How It Works

Claude Code reads its config from `~/.claude/`. Claude Switch creates separate directories (`~/.claude-work/`, `~/.claude-personal/`) and tells Claude which one to use via `CLAUDE_CONFIG_DIR`.

```
~/.claude/              ← default profile
~/.claude-work/         ← work profile
~/.claude-personal/     ← personal profile
```

**Shared** across profiles (via symlinks):
- `skills/` — your custom skills
- `settings.json` — preferences
- `CLAUDE.md` — global instructions
- `plugins/` — installed plugins

**Isolated** per profile:
- OAuth credentials (macOS Keychain)
- Session history
- Usage tracking
- Project permissions

#### Syncing sessions across profiles

Hit your usage limit on one profile? Sync sessions to another and `/resume` right where you left off:

```bash
claude-switch sync           # bidirectional sync, all profiles
claude-switch sync --dry-run # preview what would change
claude-switch sync -v        # show per-file detail
```

`sync` copies `projects/` and `plans/` between all profiles using a "latest wins" strategy — safe to run repeatedly.

---

### FAQ

<details>
<summary><strong>Does this work with Claude Pro, Max, Team, and Enterprise?</strong></summary>

Yes. Any combination of Claude account types works. A common setup is Team/Enterprise for work + Pro/Max for personal projects.

</details>

<details>
<summary><strong>Can I run both profiles at the same time?</strong></summary>

Yes. Each terminal is an independent Claude session with its own login. That's the whole point.

</details>

<details>
<summary><strong>What about my existing Claude setup?</strong></summary>

Untouched. Your current `~/.claude/` directory becomes your "default" profile. Claude Switch never modifies it — it only creates new directories alongside it.

</details>

<details>
<summary><strong>Do I need to re-login every time?</strong></summary>

No. You log in once per profile. The OAuth tokens are stored in the macOS Keychain and persist across sessions.

</details>

<details>
<summary><strong>What if I want different skills per profile?</strong></summary>

By default, skills are symlinked (shared). To use separate skills, remove the symlink and copy the skills directory instead:

```bash
rm ~/.claude-work/skills
cp -r ~/.claude/skills ~/.claude-work/skills
```

</details>

<details>
<summary><strong>Does this work on Linux?</strong></summary>

Yes. The only macOS-specific part is Keychain storage for OAuth tokens. On Linux, Claude Code stores credentials in `~/.claude/.credentials.json`, which is already isolated per config directory.

</details>

<details>
<summary><strong>Which shells are supported?</strong></summary>

`claude-switch` itself works from any shell. The `claude-<name>` shortcuts are set up for **zsh** (an alias in `~/.zshrc`) and **fish** (one autoloaded function file per profile in `~/.config/fish/functions/`). You get the fish shortcut when fish is your login shell or `~/.config/fish` exists. If neither zsh nor fish is detected, the zsh alias is used. In fish the shortcut works right away; in zsh, run `source ~/.zshrc` first.

</details>

<details>
<summary><strong>Can I continue a conversation after hitting my usage limit?</strong></summary>

Yes. Run `claude-switch sync` after hitting your limit, then launch a different profile and use `/resume` to pick up where you left off. The sync copies session files bidirectionally so each profile has a complete view of all conversations.

</details>

<details>
<summary><strong>Does this violate Anthropic's Terms of Service?</strong></summary>

No. Claude Switch is a local shell script that manages separate `~/.claude/` config directories. It doesn't touch, extract, or relay any OAuth tokens. It simply sets the `CLAUDE_CONFIG_DIR` environment variable and launches the official `claude` binary. All authentication and API calls are handled directly by Claude Code — nothing leaves your machine through claude-switch.

</details>

---

### Requirements

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) v2.x+
- [gum](https://github.com/charmbracelet/gum) (auto-installed via Homebrew if missing)
- macOS or Linux
- bash 3.2+

---

## Contributing

Contributions welcome. Open an issue or PR.

---

## License

MIT

---

<div align="center">

**Claude Switch** is not affiliated with Anthropic.

</div>
