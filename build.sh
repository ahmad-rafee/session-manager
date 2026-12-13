#!/usr/bin/env bash
# Cross-compile the Windows app from WSL and install it for the current Windows user.
# Needs: rustup target x86_64-pc-windows-gnu, and gcc-mingw-w64-x86-64.
set -euo pipefail
cd "$(dirname "$0")/src-tauri"
source "$HOME/.cargo/env"
cargo build --release
DEST="$(wslpath "$(cmd.exe /c 'echo %LOCALAPPDATA%' 2>/dev/null | tr -d '\r')")/Programs/SessionManager"
mkdir -p "$DEST"
taskkill.exe /IM SessionManager.exe /F >/dev/null 2>&1 || true
sleep 1
cp target/x86_64-pc-windows-gnu/release/SessionManager.exe target/x86_64-pc-windows-gnu/release/WebView2Loader.dll "$DEST/"
echo "Installed to $DEST"
