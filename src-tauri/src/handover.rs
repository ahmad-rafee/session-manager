//! Handing a session over to the other CLI: Claude Code → Codex, or Codex → Claude Code.
//!
//! Raw session files are mostly tool output, snapshots and repeated records (often 50× the
//! conversation itself), and Codex's are compressed. So the handover writes the conversation as
//! clean Markdown next to the user's home, then starts the other CLI in the same folder and
//! distro with a prompt that points at it. The new agent reads it itself; nothing is summarized.

use crate::parse::{self, Msg};
use crate::sources::{distro_root, linux_to_unc, no_window, Source};
use crate::store::{Session, Store};
use serde::Serialize;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Marker at the start of the opening prompt; the index uses it to link the two sessions.
pub const MARKER: &str = "Switchboard handover from ";

/// How much of a tool call or tool result to keep in the export.
const TOOL_LINE: usize = 240;
const TOOL_ERROR: usize = 600;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandedOver {
    pub target: String,
    /// The export, as the new agent sees the path (Linux path for WSL sessions).
    pub transcript: String,
    pub prompt: String,
    pub cwd: Option<String>,
    pub chars: usize,
}

fn tool_name(t: &str) -> &'static str {
    if t == "claude" {
        "Claude Code"
    } else {
        "Codex"
    }
}

/// The conversation as Markdown: your messages and the replies in full, tool calls on one line,
/// tool results only when they failed.
pub fn export_markdown(s: &Session, msgs: &[Msg], raw_path: &str) -> String {
    let from = tool_name(&s.meta.tool);
    let mut md = String::new();
    let _ = writeln!(md, "# Handover: {}\n", s.meta.title);
    let _ = writeln!(md, "- **From:** {from} session `{}`", s.meta.id);
    if let Some(c) = &s.meta.cwd {
        let _ = writeln!(md, "- **Folder:** `{c}`");
    }
    if let Some(b) = &s.meta.branch {
        let _ = writeln!(md, "- **Branch:** `{b}`");
    }
    let _ = writeln!(
        md,
        "- **Active:** {} → {}",
        s.meta.start.as_deref().unwrap_or("?"),
        s.meta.end.as_deref().unwrap_or("?")
    );
    let _ = writeln!(
        md,
        "- **Raw session file** (full tool output): `{raw_path}`"
    );
    let _ = writeln!(
        md,
        "\nBelow is the conversation. Tool calls are shortened to one line; tool results appear only where they failed. The repository may have changed since, so check it before relying on this.\n"
    );
    let mut last_role = "";
    for m in msgs {
        let ts =
            m.ts.as_deref()
                .map(|t| t.get(..16).unwrap_or(t).replace('T', " "))
                .unwrap_or_default();
        match m.role {
            "user" => {
                let _ = writeln!(md, "\n## User · {ts}\n\n{}\n", m.text.trim());
            }
            "assistant" => {
                let _ = writeln!(md, "\n## {from} · {ts}\n\n{}\n", m.text.trim());
            }
            "tool" => {
                if last_role != "tool" && last_role != "tool_result" {
                    md.push('\n');
                }
                let name = m.name.as_deref().unwrap_or("tool");
                let _ = writeln!(
                    md,
                    "- 🔧 `{name}` {}",
                    parse::clip(&parse::one_line(&m.text), TOOL_LINE)
                );
            }
            "tool_result" if m.error => {
                let _ = writeln!(
                    md,
                    "  - ⚠️ failed: {}",
                    parse::clip(&parse::one_line(&m.text), TOOL_ERROR)
                );
            }
            _ => {}
        }
        last_role = m.role;
    }
    md
}

/// Home folder of the session's tool root (`…/.claude` → `…`), as (path for Windows, path for the agent).
fn home_of(src: &Source) -> Option<(PathBuf, String)> {
    let home = src.root.parent()?.to_path_buf();
    let agent = match &src.distro_root {
        Some(root) => {
            let rel = home.strip_prefix(root).ok()?;
            format!("/{}", rel.to_string_lossy().replace('\\', "/"))
        }
        None => home.to_string_lossy().into_owned(),
    };
    Some((home, agent))
}

fn agent_path(src: &Source, windows_path: &Path) -> String {
    match &src.distro_root {
        Some(root) => windows_path
            .strip_prefix(root)
            .map(|rel| format!("/{}", rel.to_string_lossy().replace('\\', "/")))
            .unwrap_or_else(|_| windows_path.to_string_lossy().into_owned()),
        None => windows_path.to_string_lossy().into_owned(),
    }
}

/// Keeps a typed note safe inside the shell command: no quotes, separators or expansions.
fn safe_note(note: &str) -> String {
    parse::one_line(note)
        .chars()
        .map(|c| match c {
            '\'' => '’',
            '"' => '”',
            ';' => ',',
            '&' | '|' | '<' | '>' | '^' | '%' | '`' | '$' | '\\' | '!' => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}

pub fn handover(store: &Store, s: &Session, note: &str) -> Result<HandedOver, String> {
    if s.remote {
        return Err("This is the Windows copy of a Claude desktop session over SSH; hand over the WSL copy instead.".into());
    }
    let target = if s.meta.tool == "claude" {
        "codex"
    } else {
        "claude"
    };
    let src = store
        .sources
        .read()
        .unwrap()
        .iter()
        .find(|x| x.key == s.source)
        .cloned()
        .ok_or("Unknown session source")?;

    let msgs = if s.meta.tool == "claude" {
        parse::claude_transcript(&s.file)
    } else {
        parse::codex_transcript(&s.file)
    }
    .map_err(|e| e.to_string())?;
    let raw = agent_path(&src, &s.file);
    let md = export_markdown(s, &msgs, &raw);

    // ~/.cache/switchboard/handover-<id>.md, inside the distro for WSL sessions, so both CLIs
    // can read it, and outside the repo so it never ends up in git.
    let (home, home_agent) = home_of(&src).ok_or("Couldn't find the home folder")?;
    let dir = home.join(".cache").join("switchboard");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let file_name = format!("handover-{}.md", s.meta.id);
    std::fs::write(dir.join(&file_name), &md).map_err(|e| e.to_string())?;
    let transcript = if src.distro_root.is_some() {
        format!("{home_agent}/.cache/switchboard/{file_name}")
    } else {
        dir.join(&file_name).to_string_lossy().into_owned()
    };

    let from = tool_name(&s.meta.tool);
    let note = safe_note(note);
    let prompt = format!(
        "{MARKER}{} session {}. You are taking over this task from {from}. Read the conversation at {transcript} first, then check the current state of the repo (git status, recent changes) and continue where it left off.{}",
        s.meta.tool,
        s.meta.id,
        if note.is_empty() { String::new() } else { format!(" Note from the user: {note}") }
    );
    let cmd = format!("{target} '{prompt}'");

    let mut wt = Command::new("wt.exe");
    wt.args(["-w", "new"]);
    let cwd = if s.env == "wsl" {
        let distro = s.distro.clone().ok_or("Unknown WSL distro")?;
        let cwd = s
            .meta
            .cwd
            .clone()
            .filter(|c| distro_root(&distro).is_some_and(|root| linux_to_unc(&root, c).is_dir()))
            .unwrap_or_else(|| "~".into());
        wt.args(["wsl.exe", "-d", &distro, "--cd", &cwd, "-e", "bash", "-lic"])
            .arg(format!("{cmd} || true && exec bash"));
        Some(cwd)
    } else {
        let cwd = s.meta.cwd.clone().filter(|c| Path::new(c).is_dir());
        if let Some(c) = &cwd {
            wt.args(["-d", c]);
        }
        // Separate arguments: Windows Terminal passes the rest of its command line to cmd.exe
        // as written, so the prompt arrives as one quoted argument.
        wt.args(["cmd.exe", "/k", target, &prompt]);
        cwd
    };
    no_window(&mut wt)
        .spawn()
        .map_err(|e| format!("Couldn't start Windows Terminal ({e})."))?;
    Ok(HandedOver {
        target: target.into(),
        transcript,
        prompt,
        cwd,
        chars: md.len(),
    })
}

/// Reads the session id back out of an opening prompt that starts with [`MARKER`].
pub fn parse_marker(first_prompt: &str) -> Option<String> {
    let rest = first_prompt.trim_start().strip_prefix(MARKER)?;
    let mut words = rest.split_whitespace();
    let _tool = words.next()?;
    if words.next()? != "session" {
        return None;
    }
    let id = words.next()?.trim_end_matches(['.', ',']);
    (id.len() >= 8).then(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_round_trip() {
        let p = format!(
            "{MARKER}claude session 22c6d24c-27a4-4d06-ba9d-f5b3ec96f32b. You are taking over"
        );
        assert_eq!(
            parse_marker(&p).as_deref(),
            Some("22c6d24c-27a4-4d06-ba9d-f5b3ec96f32b")
        );
        assert_eq!(parse_marker("hello"), None);
    }

    #[test]
    fn notes_are_shell_safe() {
        assert_eq!(
            safe_note("don't; rm -rf $HOME & \"x\""),
            "don’t, rm -rf HOME ”x”"
        );
    }
}
