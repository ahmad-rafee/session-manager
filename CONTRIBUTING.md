# Contributing to Switchboard

Thanks for helping. Bug reports, ideas, docs fixes and code are all welcome. This guide explains how to get set up and what makes a change easy to merge.

## Before you start

- **Bugs:** [open an issue](../../issues/new/choose) with your Windows version, the app version, and what you saw. If the bug is about a particular session, describe the shape of its file (which records, which fields) rather than attaching it. Session files hold your conversations, and they often contain secrets.
- **Features:** for anything bigger than a small fix, open an issue first so we can agree on the approach before you write the code.
- **Security problems:** don't open a public issue. Use [private vulnerability reporting](../../security/advisories/new) instead.

## Set up

You need Rust stable (`rustup`) and Windows 10 or 11. There are two ways to build:

| Where you work | Toolchain | Build and run |
|---|---|---|
| Windows | MSVC (Visual Studio Build Tools, "Desktop development with C++") | `cd src-tauri` then `cargo run --target x86_64-pc-windows-msvc` |
| WSL | MinGW cross-compile: `sudo apt install gcc-mingw-w64-x86-64`, `rustup target add x86_64-pc-windows-gnu` | `./build.sh`, then start `%LOCALAPPDATA%\Programs\Switchboard\Switchboard.exe` |

`src-tauri/.cargo/config.toml` makes `x86_64-pc-windows-gnu` the default target, so `build.sh` works from WSL. On Windows, always pass `--target x86_64-pc-windows-msvc`.

The app keeps its caches in `%LOCALAPPDATA%\local.switchboard.desktop`. If you change what gets indexed, delete `index-cache.json` and `text-cache.json` there, or bump `META_VERSION` in `parse.rs`, so old caches are re-read.

## How the code is laid out

```
src-tauri/src/main.rs      window, tray, and the commands the UI calls
src-tauri/src/sources.rs   finds .claude / .codex folders on Windows and in WSL distros
src-tauri/src/parse.rs     reads Claude and Codex JSONL (and .jsonl.zst) into Meta and Msg
src-tauri/src/projects.rs  finds the project (git root) for each session folder
src-tauri/src/usage.rs     token usage in 5-minute buckets, Codex limits, Claude window estimate
src-tauri/src/store.rs     index, caches, full-text search, live status
src-tauri/src/actions.rs   resume, rename, trash
src-tauri/src/handover.rs  hand a session to the other CLI: Markdown export, launch, link marker
ui/index.html              the whole interface: plain HTML, CSS and JS, with no build step
```

The UI calls Rust through `call(cmd, args)`, which wraps `window.__TAURI__.core.invoke`. To add a feature, you usually write a `#[tauri::command]` in `main.rs` that runs its work through `spawn_blocking`, register it in `invoke_handler`, and call it from `ui/index.html`.

## Guidelines

- **Never lose a user's sessions.** Anything that writes to `~/.claude` or `~/.codex` must:
  - add to files rather than rewrite them (the CLIs may be writing at the same moment),
  - refuse to touch sessions that are running,
  - be undoable.

  Use the trash instead of deleting.
- **Stay local.** Don't add network calls, telemetry or analytics. The app must work offline.
- **Keep it fast over `\\wsl.localhost`.** Reading WSL files from Windows goes through 9P, where every stat and open is slow:
  - read with large buffers,
  - cache by file size and mtime,
  - never walk a whole home folder.
- **Don't wake sleeping distros.** Only read distros that are already running or were seen before.
- **The formats aren't documented.** Claude Code and Codex change their session files without notice. Parse defensively, skip records you don't understand, and never fail on one bad line.
- **The UI stays dependency-free.** No framework and no bundler. Keep it accessible: real buttons, visible focus, and keyboard shortcuts that don't fire while a dialog is open.

## Before you open a pull request

Run these from `src-tauri/`. CI runs them on Windows too:

```bash
cargo fmt --check
cargo clippy --release -- -D warnings
cargo test --release --target x86_64-pc-windows-msvc   # on Windows; Tauri needs GTK to build tests on Linux
```

Then try your change in the real app: start it, use the feature, and check the cases next to it (an empty list, a WSL session and a Windows session, a running session). For UI changes, include a screenshot in the pull request, using made-up sessions rather than your own.

Keep pull requests focused. Write commit messages that say what changed and why, in the imperative ("Fold agent tasks per project", not "folded tasks").

## Releases

Maintainers publish a release by pushing a `v*` tag. [`release.yml`](.github/workflows/release.yml) builds the exe, stamps the tag's version into it, and publishes a zip with its SHA-256. Tags with a suffix, like `v1.2.0-beta.1`, become prereleases.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
