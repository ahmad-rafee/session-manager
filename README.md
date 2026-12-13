# Session Manager

A Windows desktop app to browse, search, resume, rename and clean up your **Claude Code** and **Codex** sessions, from Windows and from every WSL distro, in one window.

It's a single Rust ([Tauri](https://tauri.app)) executable. It reads the session files both tools already write: no accounts, no cloud.

| Tool | Windows | WSL (read via `\\wsl.localhost\<distro>`) |
|---|---|---|
| Claude Code | `%USERPROFILE%\.claude\projects\*\*.jsonl` | `~/.claude/projects/*/*.jsonl` |
| Codex | `%USERPROFILE%\.codex\sessions`, `archived_sessions` (`.jsonl.zst`) | `~/.codex/sessions`, `archived_sessions` |

## Features

- **Full-text search:** searches everything you and the assistant wrote in every session, plus titles, folders, branches and ids.
  - Use `"quotes"` for phrases. All terms must match.
  - Results show a highlighted snippet and a match count. "Most matches" sorts by relevance.
  - An opened transcript jumps to the first match, and ▲ / ▼ step through the rest.
- **Projects:** sessions are grouped by project, meaning the git repo around their folder.
  - Worktrees (`.claude/worktrees/…`, `.codex/worktrees/…`), subfolders and `/mnt/c/…` copies of Windows folders join their repo.
  - Groups open and close with a click, and the app remembers your choice. Groups active in the last 3 days start open.
  - You can also group by day, or turn grouping off.
- **Agent tasks:** sessions started by a program rather than by you are folded into one "N agent tasks" row per project. These are `codex exec` runs, Codex sub-agents, Codex driven by Claude Code's plugin, and Claude SDK runs. You can also show them inline, show only them, or hide them.
- **Filters:** by tool, by Windows or WSL, by project, running only, and hide empty.
- **Live status:** running Claude sessions show as busy or idle, with their process id.
- **Transcript view:** shows your messages and the replies. Tool calls are folded away unless you turn them on.
- **Resume:** one click opens Windows Terminal in the session's folder and runs `claude --resume <id>` or `codex resume <id>`. It uses the right WSL distro or Windows, and you can also copy the command.
- **Rename:** Claude titles are saved as a `custom-title` record and Codex titles in `session_index.jsonl`, so both CLIs show the new name.
- **Trash:** move one session or a selected group to trash, then restore or delete for good. Running sessions are protected.
- **Tray app:** closing the window keeps the app in the tray, and it rescans every minute.

## Install

Download `SessionManager-<version>-windows-x64.zip` from [Releases](../../releases), unzip it, and run `SessionManager.exe`. WebView2 ships with Windows 10 and 11.

### Which WSL distros are read

The app scans the WSL distros that are running, plus any distro where it found sessions before. It skips Docker, Podman and Rancher VMs. To choose the distros yourself, set `SM_DISTROS`, for example `SM_DISTROS=Ubuntu-22.04,Debian`.

### Where the app keeps its data

Caches, trash and settings are kept in `%LOCALAPPDATA%\local.sessionmanager.desktop`. Trashed sessions are moved there, not deleted. Nothing is deleted until you empty the trash.

## Build

Rust stable and Tauri 2. The UI is the single page `ui/index.html`, which calls the commands in `src-tauri/src/main.rs`.

```
src-tauri/src/main.rs      window, tray, commands the UI calls
src-tauri/src/sources.rs   finds .claude / .codex folders on Windows and in WSL
src-tauri/src/parse.rs     reads Claude and Codex JSONL (and .jsonl.zst)
src-tauri/src/store.rs     index, caches, full-text search, live status
src-tauri/src/projects.rs  finds the project (git root) for each session folder
src-tauri/src/actions.rs   resume, rename, trash
ui/index.html              the interface
```

**On Windows**, with the MSVC toolchain:

```powershell
cd src-tauri
cargo build --release --target x86_64-pc-windows-msvc
```

**From WSL**, cross-compiling to `x86_64-pc-windows-gnu`. This target is the default in `src-tauri/.cargo/config.toml`:

```bash
sudo apt install gcc-mingw-w64-x86-64
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --target x86_64-pc-windows-gnu
./build.sh   # builds and installs to %LOCALAPPDATA%\Programs\SessionManager
```

The GNU build needs `WebView2Loader.dll` next to the exe; `build.sh` copies it.

## Releases

Tag a commit and push the tag:

```bash
git tag v1.0.0 && git push origin v1.0.0
```

[`release.yml`](.github/workflows/release.yml) builds the exe with MSVC on a Windows runner and stamps the tag's version into it. It publishes a GitHub release with a zip and a SHA-256 file. Tags with a suffix, like `v1.1.0-beta.1`, become prereleases. To get a test zip without releasing, use **Actions → Release → Run workflow**.
