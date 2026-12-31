<p align="center"><img src="crates/app/assets/logo/boxfish.svg" width="112" alt="Boxfish logo"></p>

<h1 align="center">Boxfish</h1>

<p align="center"><b>An SSH client where AI agents work on your servers without getting your passwords or&nbsp;keys</b></p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-555?style=flat-square" alt="Windows">
  <img src="https://img.shields.io/badge/macOS-555?style=flat-square" alt="macOS">
  <img src="https://img.shields.io/badge/Rust-1.100%2B-555?style=flat-square" alt="Rust 1.100+">
</p>

<p align="center">English · <a href="README.ru.md">Русский</a></p>

<p align="center">
  <a href="#features">Features</a> &nbsp;·&nbsp;
  <a href="#download">Install</a> &nbsp;·&nbsp;
  <a href="#connect-an-agent">Connect&nbsp;an&nbsp;agent</a> &nbsp;·&nbsp;
  <a href="docs/guide.en.md">Guide</a>
</p>

<p align="center"><img src="docs/images/en/agent-request.png" width="100%" alt="A terminal with a card where an agent asks permission to run a command"></p>

## The agent works, you decide

Connect Claude Code, Codex or another program that supports MCP. It runs commands and works with files through Boxfish, and **never gets the passwords or keys you sign in with**. Where a host is set to ask, **you see the exact command and allow or deny it**.

## Features

An SSH client for Windows and macOS with the terminal, server files, saved commands and tunnels in one window.

### Hosts

All your servers in one list, arranged in groups, with search and a mark for production servers. You can import hosts from `~/.ssh/config`.

<p><img src="docs/images/en/hosts.png" width="100%" alt="The host list with groups and production marks"></p>

### Agents under control

You set access for each host: none, ask or allow. On a production server the agent still asks before it acts, even if the host is set to allow, until you yourself give it full access for a while: 15 minutes, 1 hour or your own time up to 24 hours. You can take that access back at any moment.

While it is asking, only the server's state and its list of containers are read from it without asking. On any host it may use, the agent also sees the host's details and saved snippets without asking. A journal records what agents do.

<p><img src="docs/images/en/agents.png" width="100%" alt="The Agents page: available hosts and the journal"></p>

### Files next to the terminal

Browse the server's files, drag them in to upload, download them, edit them in the built-in editor or your own, and follow logs. Files on your computer can be shown side by side with the server's.

<p><img src="docs/images/en/files.png" width="100%" alt="The server's file tree next to the terminal"></p>

### Snippets

Saved commands, shared by all hosts or kept for one. A click pastes a command into the terminal; the ▷ button runs it.

<p><img src="docs/images/en/snippets.png" width="100%" alt="Saved commands next to the terminal"></p>

### Tunnels

Forward a port on your computer to a server and turn it on or off with a switch.

<p><img src="docs/images/en/tunnels.png" width="100%" alt="A running tunnel"></p>

### And more

**Terminal**<br>
Tabs, up to four terminals on one screen, search in the output and automatic reconnection. Tabs of the same host share one connection.

**Docker**<br>
Containers grouped by Compose project, with their logs and start, stop and restart.

**Keys**<br>
Keeps its own encrypted copies of private keys, and can make a new one or install it on a host.

**Telegram**<br>
Answer an agent's request from your phone, using your own bot.

**Themes and languages**<br>
Six built-in themes, plus your own. English and Russian.

## Download

Both files are on the [releases page](https://github.com/uitlaber/boxfish/releases/latest). What changed is in the [changelog](CHANGELOG.md).

- **Windows:** `Boxfish-Setup-<version>.exe`. It is not signed; the [guide](docs/guide.en.md#installing-on-windows) explains what SmartScreen says and what to do.
- **macOS:** `Boxfish-<version>-macos-arm64.dmg`. Apple Silicon only, not signed with a developer certificate and not notarized, tested on macOS 26 only; Intel is not tested. macOS blocks the first start: allow it in System Settings, Privacy & Security. Details are in [docs/macos.md](docs/macos.md) (in Russian).

For anything else, build from source.

## Build and run

### Windows

You need [Rust](https://rustup.rs) with the MSVC toolchain (tested with 1.100) and Visual Studio Build Tools with the “Desktop development with C++” workload. Tested on Windows 11.

```powershell
git clone https://github.com/uitlaber/boxfish.git
cd boxfish
cargo build --release -p boxfish
.\target\release\boxfish.exe
```

<details>
<summary>The single file and the installer</summary>
<br>

The first build takes a few minutes. The result is a single file, `boxfish.exe`, which you can put in any folder. An agent's settings hold the path to this file, so connect the agent again if you move it.

**Installer.** You also need [Inno Setup 6](https://jrsoftware.org/isdl.php) (`winget install --id JRSoftware.InnoSetup -e`):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows-installer.ps1
```

The result is `target\Boxfish-Setup-<version>.exe`, which is not signed. The [guide](docs/guide.en.md#installing-on-windows) explains how to install and remove it.

</details>

### macOS

You need [Rust](https://rustup.rs) 1.100 or newer and Xcode or its command line tools (`xcode-select --install`). Tested on macOS 26 with Apple silicon.

```bash
git clone https://github.com/uitlaber/boxfish.git
cd boxfish
scripts/macos-app.sh
open target/Boxfish.app
```

<details>
<summary>What the script builds</summary>
<br>

The script builds `target/Boxfish.app` with an icon and a signature. The app is meant only for the Mac that built it. You can move it to Applications. Details and limitations are in [docs/macos.md](docs/macos.md) (in Russian).

</details>

## Connect an agent

In Boxfish, open Agents → Connect and copy the command shown there. For Claude Code and Codex it looks like this:

```powershell
claude mcp add --scope user boxfish -- "C:\Programs\boxfish.exe" mcp
codex mcp add boxfish -- "C:\Programs\boxfish.exe" mcp
```

On a Mac the path is different: `/Applications/Boxfish.app/Contents/MacOS/boxfish`.

Boxfish must be running, but its window may be hidden. By default agents see no hosts at all; you turn on access in the settings of each host. The [guide](docs/guide.en.md#agents) has more.

## Where data is kept

<details>
<summary>Folders and password storage on Windows and macOS</summary>
<br>

| What | Windows | macOS |
| --- | --- | --- |
| Hosts, snippets, tunnels, themes, settings, agent journal | `%APPDATA%\Boxfish` | `~/Library/Application Support/Boxfish` |
| Passwords and key passphrases | Windows Credential Manager | Keychain |
| Private keys added to Boxfish, encrypted | `%APPDATA%\Boxfish\keys` | `~/Library/Application Support/Boxfish/keys` |
| Keys of known servers | `~/.ssh/known_hosts`, shared with OpenSSH | `~/.ssh/known_hosts`, shared with OpenSSH |

Boxfish only reads `~/.ssh/config`.

</details>

## Development

<details>
<summary>Tests, a toy server and the layout of the code</summary>
<br>

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
```

You can try the program without a real server by running a toy one. It listens only on `127.0.0.1`, lets in any user with the password `secret` and understands the commands `logs`, `colors` and `flood 1000`:

```powershell
cargo run -p boxfish --example demo_sshd -- 2222 secret
```

In another window, start Boxfish with a separate data folder so that your own hosts stay untouched, then connect to `demo@127.0.0.1:2222`:

```powershell
$env:BOXFISH_DATA_DIR = "$env:TEMP\boxfish-demo"
cargo run
```

On a Mac: `BOXFISH_DATA_DIR="$(mktemp -d)" cargo run`.

| Folder | What is inside |
| --- | --- |
| `crates/app` | Window, tabs, hosts, settings |
| `crates/core` | SSH, storage of hosts and passwords, themes |
| `crates/terminal` | Terminal |
| `crates/files` | Server files and the editor |
| `crates/tools` | Snippets and tunnels |
| `crates/mcp` | MCP server, permissions and the agent journal |
| `crates/agents` | Agents page and the request card |
| `crates/telegram` | Answering agents' requests from Telegram |
| `crates/lang` | Interface languages |

Interface texts in the code are in Russian, and the English translation is in `crates/lang/src/en.json`. A test fails if a text has no translation.

</details>

## Status

Version 0.1.1, an early release. What is missing or untested:

- no automatic updates; the Windows installer is not signed;
- `ProxyJump` in `~/.ssh/config` is ignored; choose the intermediate server in the [host settings](docs/guide.en.md#first-connection) instead;
- the macOS app has no Developer ID signature and is not notarized, and Intel Macs are not tested: see [docs/macos.md](docs/macos.md) (in Russian);
- the appearance at 125% and 150% display scaling has not been checked.

## License

Boxfish is released under the [MIT License](LICENSE).

The licences of everything else inside the program are in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt). Third-party icons: [Simple Icons](crates/app/assets/NOTICE.md) and [Material Icon Theme](crates/files/assets/LICENSE-material-icon-theme).
