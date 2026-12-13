//! Reading Claude Code and Codex session files (JSONL, optionally zstd-compressed).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use crate::usage::{self, Usage};

/// Session metadata extracted from one file. Cached on disk by file size + mtime.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub id: String,
    pub tool: String,
    pub title: String,
    pub custom_title: Option<String>,
    pub first_prompt: Option<String>,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub version: Option<String>,
    pub origin: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub messages: u32,
    pub user_msgs: u32,
    pub archived: bool,
    /// Started by another program or agent (codex exec, Codex sub-agents, Claude SDK runs),
    /// not typed by you.
    #[serde(default)]
    pub agent: bool,
    /// For Codex sub-agents: the session that spawned this one.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Session this one took over from, through Switchboard's handover.
    #[serde(default)]
    pub handed_from: Option<String>,
}

/// Bump when Meta gains fields, so cached entries are re-read.
pub const META_VERSION: u32 = 5;

/// One transcript entry as the UI shows it.
#[derive(Serialize, Clone, Debug)]
pub struct Msg {
    pub role: &'static str, // user | assistant | tool | tool_result
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
}

const TOOL_CLIP: usize = 1500;

// ---------- helpers ----------

pub fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    match s.char_indices().nth(n.saturating_sub(1)) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn head_has(line: &str, needles: &[&str]) -> bool {
    let h = &line.as_bytes()[..line.len().min(320)];
    needles
        .iter()
        .any(|n| h.windows(n.len()).any(|w| w == n.as_bytes()))
}

/// Calls `f` for each non-empty line. Large buffers matter: files under \\wsl.localhost
/// are read over 9P, which is slow with small reads.
pub fn for_each_line(path: &Path, mut f: impl FnMut(&str)) -> io::Result<()> {
    let file = File::open(path)?;
    let mut reader: Box<dyn BufRead> = if path.extension().is_some_and(|e| e == "zst") {
        Box::new(BufReader::with_capacity(
            1 << 20,
            zstd::stream::read::Decoder::new(file)?,
        ))
    } else {
        Box::new(BufReader::with_capacity(4 << 20, file))
    };
    let mut buf = Vec::with_capacity(1 << 16);
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_end();
        if !line.is_empty() {
            f(line);
        }
    }
}

// ---------- Claude Code ----------

const CLAUDE_SKIP: &[&str] = &[
    r#"{"type":"api-request"#,
    r#"{"type":"file-history-snapshot""#,
    r#"{"type":"attachment""#,
    r#"{"type":"atis-latch""#,
    r#"{"type":"mode""#,
    r#"{"type":"permission-mode""#,
    r#"{"type":"session-owner""#,
    r#"{"type":"tools-used""#,
];

fn claude_skip(line: &str) -> bool {
    CLAUDE_SKIP.iter().any(|p| line.starts_with(p))
}

fn claude_boiler(t: &str) -> bool {
    let t = t.trim_start();
    [
        "<command-",
        "<local-command",
        "<system-reminder",
        "<bash-",
        "<task-notification",
        "Caveat:",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

fn claude_user_text(msg: &Value) -> String {
    match msg.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| str_of(b, "type") == Some("text"))
            .filter_map(|b| str_of(b, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn truthy(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

pub fn index_claude(path: &Path) -> io::Result<(Meta, Usage)> {
    let mut m = Meta {
        id: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        tool: "claude".into(),
        ..Default::default()
    };
    let (mut ai_title, mut summary) = (None, None);
    let (mut users, mut assistants) = (0u32, 0u32);
    let mut acc = usage::Acc::default();
    for_each_line(path, |line| {
        if claude_skip(line) {
            return;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if str_of(&d, "type") == Some("assistant") {
            acc.claude_line(&d);
        }
        match str_of(&d, "type") {
            Some("custom-title") => {
                return m.custom_title = str_of(&d, "customTitle").map(String::from)
            }
            Some("ai-title") => return ai_title = str_of(&d, "aiTitle").map(String::from),
            Some("summary") => return summary = str_of(&d, "summary").map(String::from),
            _ => {}
        }
        if let Some(ts) = str_of(&d, "timestamp") {
            if m.start.is_none() {
                m.start = Some(ts.into());
            }
            m.end = Some(ts.into());
        }
        if let Some(c) = str_of(&d, "cwd") {
            m.cwd = Some(c.into());
        }
        if let Some(b) = str_of(&d, "gitBranch").filter(|b| *b != "HEAD") {
            m.branch = Some(b.into());
        }
        if let Some(v) = str_of(&d, "version") {
            m.version = Some(v.into());
        }
        if str_of(&d, "entrypoint").is_some_and(|e| e.starts_with("sdk")) {
            m.agent = true;
        }
        let side = truthy(&d, "isSidechain");
        match str_of(&d, "type") {
            Some("user") if !side && !truthy(&d, "isMeta") => {
                let t = d.get("message").map(claude_user_text).unwrap_or_default();
                if !t.is_empty() && !claude_boiler(&t) {
                    users += 1;
                    if m.first_prompt.is_none() {
                        m.first_prompt = Some(clip(&one_line(&t), 200));
                    }
                }
            }
            Some("assistant") if !side => {
                let has_text = d
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .is_some_and(|c| c.iter().any(|b| str_of(b, "type") == Some("text")));
                if has_text {
                    assistants += 1;
                }
            }
            _ => {}
        }
    })?;
    m.title = m
        .custom_title
        .clone()
        .or(ai_title)
        .or(summary)
        .or_else(|| m.first_prompt.clone())
        .unwrap_or_else(|| "(empty session)".into());
    m.user_msgs = users;
    m.handed_from = m
        .first_prompt
        .as_deref()
        .and_then(crate::handover::parse_marker);
    m.messages = users + assistants;
    // Sub-agents (Task tool) write their own files next to the session; their tokens count too.
    let sub = path.with_extension("").join("subagents");
    if let Ok(rd) = std::fs::read_dir(&sub) {
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "jsonl") {
                let _ = for_each_line(&e.path(), |line| {
                    if line.contains(r#""usage""#) || line.contains(r#""rate_limit""#) {
                        if let Ok(d) = serde_json::from_str::<Value>(line) {
                            if str_of(&d, "type") == Some("assistant") {
                                acc.claude_line(&d);
                            }
                        }
                    }
                });
            }
        }
    }
    Ok((m, acc.finish()))
}

pub fn claude_transcript(path: &Path) -> io::Result<Vec<Msg>> {
    let mut out = Vec::new();
    for_each_line(path, |line| {
        if claude_skip(line) {
            return;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if truthy(&d, "isSidechain") {
            return;
        }
        let ts = str_of(&d, "timestamp").map(String::from);
        match str_of(&d, "type") {
            Some("user") if !truthy(&d, "isMeta") => match d.pointer("/message/content") {
                Some(Value::String(s)) => {
                    if !claude_boiler(s) {
                        out.push(Msg {
                            role: "user",
                            ts,
                            text: s.clone(),
                            name: None,
                            error: false,
                        });
                    }
                }
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        match str_of(b, "type") {
                            Some("text") => {
                                let t = str_of(b, "text").unwrap_or_default();
                                if !claude_boiler(t) {
                                    out.push(Msg {
                                        role: "user",
                                        ts: ts.clone(),
                                        text: t.into(),
                                        name: None,
                                        error: false,
                                    });
                                }
                            }
                            Some("tool_result") => {
                                let t = match b.get("content") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(Value::Array(c)) => c
                                        .iter()
                                        .filter(|x| str_of(x, "type") == Some("text"))
                                        .filter_map(|x| str_of(x, "text"))
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                    _ => String::new(),
                                };
                                out.push(Msg {
                                    role: "tool_result",
                                    ts: ts.clone(),
                                    text: clip(&t, TOOL_CLIP),
                                    name: None,
                                    error: truthy(b, "is_error"),
                                });
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            Some("assistant") => {
                for b in d
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    match str_of(b, "type") {
                        Some("text") => {
                            let t = str_of(b, "text").unwrap_or_default();
                            if !t.trim().is_empty() {
                                out.push(Msg {
                                    role: "assistant",
                                    ts: ts.clone(),
                                    text: t.into(),
                                    name: None,
                                    error: false,
                                });
                            }
                        }
                        Some("tool_use") => out.push(Msg {
                            role: "tool",
                            ts: ts.clone(),
                            text: clip(
                                &serde_json::to_string_pretty(
                                    b.get("input").unwrap_or(&Value::Null),
                                )
                                .unwrap_or_default(),
                                TOOL_CLIP,
                            ),
                            name: str_of(b, "name").map(String::from),
                            error: false,
                        }),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    })?;
    Ok(out)
}

// ---------- Codex ----------

const CODEX_SKIP: &[&str] = &[
    r#""type":"token_usage_record""#,
    r#""type":"world_state""#,
    r#""payload":{"type":"token_count""#,
    r#""payload":{"type":"item_completed""#,
    r#""payload":{"type":"reasoning""#,
    r#""payload":{"type":"thread_settings_applied""#,
    r#""payload":{"type":"additional_tools""#,
];

fn codex_boiler(t: &str) -> bool {
    let t = t.trim_start();
    [
        "# AGENTS.md instructions",
        "<environment_context>",
        "<user_instructions>",
        "<INSTRUCTIONS>",
        "<turn_aborted>",
        "<skill>",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

fn codex_text(p: &Value) -> String {
    p.get("content")
        .and_then(Value::as_array)
        .map(|c| {
            c.iter()
                .filter(|b| matches!(str_of(b, "type"), Some("input_text" | "output_text")))
                .filter_map(|b| str_of(b, "text"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// The session id is the UUID at the end of `rollout-<date>-<uuid>.jsonl[.zst]`.
pub fn codex_id_from_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy();
    let stem = name.strip_suffix(".zst").unwrap_or(&name);
    let stem = stem.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    is_uuid(id).then(|| id.to_string())
}

pub fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub fn index_codex(path: &Path) -> io::Result<(Meta, Usage)> {
    let mut m = Meta {
        id: codex_id_from_name(path).unwrap_or_default(),
        tool: "codex".into(),
        archived: path
            .components()
            .any(|c| c.as_os_str() == "archived_sessions"),
        ..Default::default()
    };
    let (mut users, mut assistants) = (0u32, 0u32);
    let mut acc = usage::Acc::default();
    for_each_line(path, |line| {
        if head_has(line, &[r#""payload":{"type":"token_count""#]) {
            if let Ok(d) = serde_json::from_str::<Value>(line) {
                acc.codex_token_count(&d);
            }
            return;
        }
        if head_has(line, CODEX_SKIP) {
            return;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some(ts) = str_of(&d, "timestamp") {
            if m.start.is_none() {
                m.start = Some(ts.into());
            }
            m.end = Some(ts.into());
        }
        let p = d.get("payload").unwrap_or(&Value::Null);
        match str_of(&d, "type") {
            Some("session_meta") => {
                if let Some(id) = str_of(p, "id") {
                    m.id = id.into();
                }
                m.cwd = str_of(p, "cwd").map(String::from);
                m.version = str_of(p, "cli_version").map(String::from);
                m.origin = str_of(p, "originator")
                    .or_else(|| str_of(p, "source"))
                    .map(String::from);
                if let Some(parent) = p
                    .pointer("/source/subagent/thread_spawn/parent_thread_id")
                    .and_then(Value::as_str)
                {
                    m.agent = true;
                    m.parent_id = Some(parent.into());
                } else if p.pointer("/source/subagent").is_some()
                    // Codex's own apps all call themselves codex*; anything else (codex_exec,
                    // "Claude Code" via the Codex plugin) is another program driving it.
                    || str_of(p, "originator").is_some_and(|o| o == "codex_exec" || !o.to_ascii_lowercase().starts_with("codex"))
                    || str_of(p, "source") == Some("exec")
                {
                    m.agent = true;
                }
                m.branch = p
                    .pointer("/git/branch")
                    .and_then(Value::as_str)
                    .map(String::from);
                if let Some(ts) = str_of(p, "timestamp") {
                    m.start = Some(ts.into());
                }
            }
            Some("turn_context") => {
                if let Some(c) = str_of(p, "cwd") {
                    m.cwd = Some(c.into());
                }
            }
            Some("response_item") if str_of(p, "type") == Some("message") => {
                let t = codex_text(p);
                match str_of(p, "role") {
                    Some("user") if !t.is_empty() && !codex_boiler(&t) => {
                        users += 1;
                        if m.first_prompt.is_none() {
                            m.first_prompt = Some(clip(&one_line(&t), 200));
                        }
                    }
                    Some("assistant") if !t.trim().is_empty() => assistants += 1,
                    _ => {}
                }
            }
            _ => {}
        }
    })?;
    m.user_msgs = users;
    m.handed_from = m
        .first_prompt
        .as_deref()
        .and_then(crate::handover::parse_marker);
    m.messages = users + assistants;
    Ok((m, acc.finish()))
}

pub fn codex_transcript(path: &Path) -> io::Result<Vec<Msg>> {
    let mut out = Vec::new();
    for_each_line(path, |line| {
        if head_has(line, CODEX_SKIP) {
            return;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if str_of(&d, "type") != Some("response_item") {
            return;
        }
        let p = d.get("payload").unwrap_or(&Value::Null);
        let ts = str_of(&d, "timestamp").map(String::from);
        match str_of(p, "type") {
            Some("message") => {
                let role = match str_of(p, "role") {
                    Some("user") => "user",
                    Some("assistant") => "assistant",
                    _ => return,
                };
                let t = codex_text(p);
                if !t.trim().is_empty() && !(role == "user" && codex_boiler(&t)) {
                    out.push(Msg {
                        role,
                        ts,
                        text: t,
                        name: None,
                        error: false,
                    });
                }
            }
            Some(kind @ ("function_call" | "custom_tool_call" | "local_shell_call")) => {
                let text = str_of(p, "arguments")
                    .or_else(|| str_of(p, "input"))
                    .map(String::from)
                    .unwrap_or_else(|| {
                        serde_json::to_string(p.get("action").unwrap_or(&Value::Null))
                            .unwrap_or_default()
                    });
                out.push(Msg {
                    role: "tool",
                    ts,
                    text: clip(&text, TOOL_CLIP),
                    name: Some(str_of(p, "name").unwrap_or(kind).to_string()),
                    error: false,
                });
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let o = match p.get("output") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                    None => String::new(),
                };
                out.push(Msg {
                    role: "tool_result",
                    ts,
                    text: clip(&o, TOOL_CLIP),
                    name: None,
                    error: false,
                });
            }
            _ => {}
        }
    })?;
    Ok(out)
}
