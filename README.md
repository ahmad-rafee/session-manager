# Switchboard

**One window for every Claude Code and Codex session on your Windows PC, including the ones inside WSL.**

Search everything you and the assistant ever wrote, see which sessions are still running, and resume one in the right terminal, distro and folder with a single click. Rename sessions so both CLIs show the new title, and clean up the ones you don't need.

Switchboard is a small Rust ([Tauri 2](https://tauri.app)) app. It reads the session files Claude Code and Codex already write. There are no accounts and no telemetry, and nothing you wrote is sent anywhere.

> [!NOTE]
> Switchboard is an independent project. Anthropic and OpenAI are not involved in making it and do not endorse it.

## Features

- **Everything in one list:** Claude Code and Codex sessions from Windows and from every WSL distro, including archived Codex sessions.
- **Full-text search** across every conversation, plus titles, folders, branches and session ids.
  - Use `"quotes"` for phrases. All terms must match.
  - Results show a highlighted snippet and a match count.
  - An opened transcript jumps to the first match, and ▲ / ▼ step through the rest.
- **Grouped by project:** sessions are grouped under the git repo they ran in.
  - Worktrees, subfolders, and `/mnt/c/…` paths that point at Windows folders join their repo.
  - You can also group by day, or turn grouping off.
- **Agent tasks folded away:** sessions started by a program rather than by you collapse into one row per project. These include `codex exec` runs, Codex sub-agents and Claude SDK runs.
- **Plan limits and usage:** made for subscription plans.
  - **Codex:** shows your 5-hour and weekly limit percentages with their reset times. These are the server's own numbers, which Codex writes to its session files.
  - **Claude Code:** doesn't write its limits to disk. The app estimates your current 5-hour window from your token usage and compares it with how much you'd used when you last hit a limit.
  - **Breakdown:** shows which projects and sessions used your tokens, how much went to agent tasks, and a 28-day chart.
- **Live status:** running Claude sessions show as busy or idle.
- **Resume in one click:** opens Windows Terminal in the session's folder, in the right distro, and runs `claude --resume <id>` or `codex resume <id>`.
- **Hand over between Claude Code and Codex:** when one hits its limit, or you want a second opinion, one click passes the conversation to the other.
  - Switchboard writes the conversation as clean Markdown to `~/.cache/switchboard/`. Tool calls are shortened to one line, so the file is a few percent of the raw session's size.
  - It then opens the other CLI in the same folder and distro, asking it to read the file, check the repo, and carry on.
  - You can add a note for the next agent.
  - The two sessions are linked in the list: "Handed over from" and "Continued in".
- **Rename:** each title is written where its CLI reads titles, so `claude` and `codex` show the new name too.
- **Trash with undo:** trash sessions one at a time or in bulk, then restore them or delete them for good. Running sessions are protected.
- **Lives in the tray:** closing the window keeps the app running, and the list refreshes every minute.

## Install

1. Download `Switchboard-<version>-windows-x64.zip` from [Releases](../../releases/latest).
2. Unzip it anywhere, for example `%LOCALAPPDATA%\Programs\Switchboard`.
3. Run `Switchboard.exe`.

You need Windows 10 or 11 with the WebView2 runtime, which is built into current Windows. To resume sessions you need [Windows Terminal](https://aka.ms/terminal), plus `claude` or `codex` installed wherever the session ran.

The app isn't code-signed yet, so the first time you run it Windows SmartScreen may warn you. Choose **More info → Run anyway**, or [build it yourself](#build-from-source).

## How it works

Switchboard only reads the files below, except when you rename or trash a session:

| Tool | On Windows | In WSL, read from `\\wsl.localhost\<distro>` |
|---|---|---|
| Claude Code | `%USERPROFILE%\.claude\projects\*\*.jsonl` | `~/.claude/projects/*/*.jsonl` |
| Codex | `%USERPROFILE%\.codex\sessions\**`, `archived_sessions\*.jsonl.zst` | `~/.codex/sessions/**`, `archived_sessions/` |

- **WSL distros:** the app scans the distros that are running, plus any distro where it found sessions before. It never starts a distro. Docker, Podman and Rancher VMs are skipped. To choose the distros yourself, set `SM_DISTROS`, for example `SM_DISTROS=Ubuntu-22.04,Debian`.
- **Speed:** the session index and the search text are cached in `%LOCALAPPDATA%\local.switchboard.desktop`. Only files that changed are read again.
- **Writes:**
  - Renaming a Claude session appends a `custom-title` record to its file. Renaming a Codex session appends a line to `~/.codex/session_index.jsonl`.
  - Trashing moves the session file into the app's data folder, and Restore moves it back.
  - Session files are only deleted when you empty the trash.

## Build from source

You need Rust stable. The UI is one page, [`ui/index.html`](ui/index.html), with no build step. It calls the Rust commands in [`src-tauri/src/main.rs`](src-tauri/src/main.rs).

**On Windows**, with the MSVC toolchain:

```powershell
cd src-tauri
cargo build --release --target x86_64-pc-windows-msvc
# → target\x86_64-pc-windows-msvc\release\Switchboard.exe
```

**From WSL**, by cross-compiling with MinGW:

```bash
sudo apt install gcc-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
./build.sh   # builds, then installs to %LOCALAPPDATA%\Programs\Switchboard
```

The GNU build needs `WebView2Loader.dll` next to the exe. `build.sh` copies it there.

## Contributing

Bug reports, ideas and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for how to set up, how the code is laid out, and what makes a good change.

## License

[MIT](LICENSE)
