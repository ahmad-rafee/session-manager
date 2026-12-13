//! Where sessions live: the Windows profile, and every WSL distro's home folders
//! (read directly through \\wsl.localhost\<distro>\...).

use crate::parse::is_uuid;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct Source {
    /// Stable id used in the UI (no ':' allowed), e.g. `claude@windows`, `codex@Ubuntu-22.04/alice`.
    pub key: String,
    pub tool: &'static str,
    pub env: &'static str, // "wsl" | "windows"
    pub distro: Option<String>,
    /// `\\wsl.localhost\<distro>` for WSL sources.
    pub distro_root: Option<PathBuf>,
    /// `.claude` or `.codex` folder.
    pub root: PathBuf,
}

pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// `wsl.exe` prints UTF-16LE unless WSL_UTF8=1.
fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes.iter().skip(1).step_by(2).all(|b| *b == 0) {
        let u: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

pub fn running_distros() -> Vec<String> {
    let Ok(out) = no_window(Command::new("wsl.exe").args(["-l", "--running", "-q"])).output()
    else {
        return vec![];
    };
    decode_wsl_output(&out.stdout)
        .lines()
        .map(|l| {
            l.trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '\u{feff}')
                .to_string()
        })
        .filter(|l| !l.is_empty())
        .collect()
}

/// Container-engine VMs never hold coding sessions.
fn is_engine_distro(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("docker-desktop") || n.contains("podman") || n.starts_with("rancher-desktop")
}

pub fn distro_root(distro: &str) -> Option<PathBuf> {
    [
        format!(r"\\wsl.localhost\{distro}"),
        format!(r"\\wsl$\{distro}"),
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_dir())
}

/// Linux path inside a distro → path readable from Windows.
pub fn linux_to_unc(distro_root: &Path, linux: &str) -> PathBuf {
    let mut p = distro_root.to_path_buf();
    for part in linux.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}

fn add_tool_roots(
    out: &mut Vec<Source>,
    home: &Path,
    env: &'static str,
    distro: Option<&str>,
    droot: Option<&Path>,
    user: &str,
) {
    for (tool, dir) in [("claude", ".claude"), ("codex", ".codex")] {
        let root = home.join(dir);
        if !root.is_dir() {
            continue;
        }
        let key = match distro {
            Some(d) => format!("{tool}@{d}/{user}"),
            None => format!("{tool}@windows"),
        };
        out.push(Source {
            key,
            tool,
            env,
            distro: distro.map(String::from),
            distro_root: droot.map(Path::to_path_buf),
            root,
        });
    }
}

/// Finds session folders. WSL distros: the running ones plus `remembered` (distros that had
/// sessions last time; reading them starts them), or exactly `SM_DISTROS` if set.
pub fn discover(remembered: &[String]) -> Vec<Source> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        add_tool_roots(&mut out, &home, "windows", None, None, "");
    }
    let mut distros: Vec<String> = match std::env::var("SM_DISTROS") {
        Ok(list) => list
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Err(_) => running_distros()
            .into_iter()
            .chain(remembered.iter().cloned())
            .filter(|d| !is_engine_distro(d))
            .collect(),
    };
    distros.sort();
    distros.dedup();
    for d in distros {
        let Some(droot) = distro_root(&d) else {
            continue;
        };
        let mut homes: Vec<(PathBuf, String)> = std::fs::read_dir(droot.join("home"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| (e.path(), e.file_name().to_string_lossy().into_owned()))
            .collect();
        homes.push((droot.join("root"), "root".into()));
        for (home, user) in homes {
            add_tool_roots(&mut out, &home, "wsl", Some(&d), Some(&droot), &user);
        }
    }
    out
}

/// Session files of one source.
pub fn list_files(src: &Source) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if src.tool == "claude" {
        // Top-level <uuid>.jsonl only; subfolders hold subagent transcripts.
        for dir in std::fs::read_dir(src.root.join("projects"))
            .into_iter()
            .flatten()
            .flatten()
        {
            for f in std::fs::read_dir(dir.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let name = f.file_name().to_string_lossy().into_owned();
                if name.strip_suffix(".jsonl").is_some_and(is_uuid) {
                    files.push(f.path());
                }
            }
        }
    } else {
        fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    walk(&p, files);
                } else {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("rollout-")
                        && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                    {
                        files.push(p);
                    }
                }
            }
        }
        walk(&src.root.join("sessions"), &mut files);
        walk(&src.root.join("archived_sessions"), &mut files);
    }
    files
}
