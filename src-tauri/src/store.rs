//! In-memory session index, on-disk caches, full-text search and live status.

use crate::parse::{self, Meta};
use crate::projects::{self, Project};
use crate::usage::{self, Usage};

/// (distro, cwd): one folder as a session saw it.
type FolderKey = (Option<String>, Option<String>);
use crate::sources::{self, Source};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MSG_CAP: usize = 20_000;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    #[serde(flatten)]
    pub meta: Meta,
    pub env: &'static str,
    pub source: String,
    pub distro: Option<String>,
    /// Claude desktop sessions run over SSH; the CLI can't resume them.
    pub remote: bool,
    pub size: u64,
    pub mtime: f64,
    pub project: Project,
    #[serde(skip)]
    pub usage: Usage,
    #[serde(skip)]
    pub file: PathBuf,
}

impl Session {
    pub fn key(&self) -> String {
        format!("{}:{}", self.source, self.meta.id)
    }
    fn sig(&self) -> String {
        format!("{}:{}", self.size, self.mtime)
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct Live {
    pub pid: u64,
    pub status: Option<String>,
    pub name: Option<String>,
}

/// What the UI receives for each session.
#[derive(Serialize)]
pub struct SessionView<'a> {
    #[serde(flatten)]
    pub s: &'a Session,
    pub live: Option<Live>,
    pub recent: bool,
}

#[derive(Serialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub last_run: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone)]
struct CachedMeta {
    sig: String,
    meta: Meta,
    #[serde(default)]
    v: u32,
    #[serde(default)]
    usage: Usage,
}

#[derive(Serialize, Deserialize, Default)]
struct TextEntry {
    sig: String,
    /// (0 = user | 1 = assistant, timestamp, text)
    msgs: Vec<(u8, Option<String>, String)>,
    #[serde(skip)]
    lower: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    #[serde(default)]
    distros: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snippet {
    pub role: &'static str,
    pub ts: Option<String>,
    pub text: String,
}

#[derive(Serialize)]
pub struct Hit {
    pub source: String,
    pub id: String,
    pub hits: usize,
    pub snippets: Vec<Snippet>,
}

pub struct Store {
    pub data_dir: PathBuf,
    pub sources: RwLock<Vec<Source>>,
    pub sessions: RwLock<Vec<Session>>,
    meta_cache: Mutex<HashMap<String, CachedMeta>>,
    text: RwLock<HashMap<String, TextEntry>>,
    pub index: Mutex<Progress>,
    pub text_index: Mutex<Progress>,
    building: AtomicBool,
    text_building: AtomicBool,
    live_cache: Mutex<Option<(Instant, HashMap<String, Live>)>>,
    /// (distro, cwd) → project. Repos rarely move, so this lives as long as the app.
    project_cache: Mutex<HashMap<FolderKey, Project>>,
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_json<T: Serialize>(path: &Path, v: &T) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if let Ok(bytes) = serde_json::to_vec(v) {
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// Lowercase terms; "quoted phrases" stay together. Same rules as the UI's highlighter.
pub fn parse_terms(q: &str) -> Vec<String> {
    let chars: Vec<char> = q.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < chars.len() && out.len() < 8 {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        if chars[i] == '"' {
            if let Some(j) = chars[i + 1..]
                .iter()
                .position(|&c| c == '"')
                .filter(|&j| j > 0)
            {
                let t: String = chars[i + 1..i + 1 + j]
                    .iter()
                    .collect::<String>()
                    .trim()
                    .to_lowercase();
                if !t.is_empty() {
                    out.push(t);
                }
                i += j + 2;
                continue;
            }
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        out.push(chars[start..i].iter().collect::<String>().to_lowercase());
    }
    out
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// A one-line excerpt that starts just before the match, so it stays visible in a narrow row.
fn snippet(text: &str, at: usize, len: usize) -> String {
    let at = floor_boundary(text, at);
    let mut start = floor_boundary(text, at.saturating_sub(32));
    if start > 0 {
        if let Some(sp) = text[start..at].find(' ') {
            start += sp + 1;
        }
    }
    let end = ceil_boundary(text, at + len + 140);
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        parse::one_line(&text[start..end]),
        if end < text.len() { "…" } else { "" }
    )
}

#[cfg(windows)]
fn windows_pid_alive(pid: u64) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
        if h.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
fn windows_pid_alive(_pid: u64) -> bool {
    false
}

impl Store {
    pub fn new(data_dir: PathBuf) -> Self {
        Store {
            data_dir,
            sources: RwLock::new(Vec::new()),
            sessions: RwLock::new(Vec::new()),
            meta_cache: Mutex::new(HashMap::new()),
            text: RwLock::new(HashMap::new()),
            // "Running" from the start, so the UI shows progress (not "nothing found") before the first scan.
            index: Mutex::new(Progress {
                running: true,
                ..Default::default()
            }),
            text_index: Mutex::new(Progress::default()),
            building: AtomicBool::new(false),
            text_building: AtomicBool::new(false),
            live_cache: Mutex::new(None),
            project_cache: Mutex::new(HashMap::new()),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.data_dir.join(name)
    }

    pub fn load_caches(&self) {
        *self.meta_cache.lock().unwrap() = read_json(&self.path("index-cache.json"));
        let mut text: HashMap<String, TextEntry> = read_json(&self.path("text-cache.json"));
        text.par_iter_mut()
            .for_each(|(_, e)| e.lower = e.msgs.iter().map(|m| m.2.to_lowercase()).collect());
        *self.text.write().unwrap() = text;
    }

    /// Rescans every source. Unchanged files (same size and mtime) come from the cache.
    pub fn build_index(&self) {
        if self.building.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut p = self.index.lock().unwrap();
            p.running = true;
            p.done = 0;
            p.total = 0;
        }
        let settings: Settings = read_json(&self.path("settings.json"));
        let srcs = sources::discover(&settings.distros);
        let mut distros: Vec<String> = srcs.iter().filter_map(|s| s.distro.clone()).collect();
        distros.sort();
        distros.dedup();
        write_json(&self.path("settings.json"), &Settings { distros });

        let jobs: Vec<(usize, PathBuf)> = srcs
            .par_iter()
            .enumerate()
            .flat_map(|(i, s)| {
                sources::list_files(s)
                    .into_iter()
                    .map(move |f| (i, f))
                    .collect::<Vec<_>>()
            })
            .collect();
        self.index.lock().unwrap().total = jobs.len();
        let done = AtomicUsize::new(0);
        let old = self.meta_cache.lock().unwrap().clone();

        let results: Vec<(String, CachedMeta, Session)> = jobs
            .par_iter()
            .filter_map(|(i, f)| {
                let src = &srcs[*i];
                let out = (|| {
                    let md = std::fs::metadata(f).ok()?;
                    let size = md.len();
                    let mtime = md
                        .modified()
                        .ok()?
                        .duration_since(UNIX_EPOCH)
                        .ok()?
                        .as_millis() as f64;
                    let sig = format!("{size}:{mtime}");
                    let key = f.to_string_lossy().into_owned();
                    let (meta, usage) = match old.get(&key) {
                        Some(c) if c.sig == sig && c.v == parse::META_VERSION => {
                            (c.meta.clone(), c.usage.clone())
                        }
                        _ if src.tool == "claude" => parse::index_claude(f).ok()?,
                        _ => parse::index_codex(f).ok()?,
                    };
                    let remote = src.tool == "claude"
                        && f.parent()
                            .and_then(|p| p.file_name())
                            .is_some_and(|n| n.to_string_lossy().starts_with("ssh-"));
                    let session = Session {
                        meta: meta.clone(),
                        env: src.env,
                        source: src.key.clone(),
                        distro: src.distro.clone(),
                        remote,
                        size,
                        mtime,
                        project: Project::default(),
                        usage: usage.clone(),
                        file: f.clone(),
                    };
                    Some((
                        key,
                        CachedMeta {
                            sig,
                            meta,
                            v: parse::META_VERSION,
                            usage,
                        },
                        session,
                    ))
                })();
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_multiple_of(25) {
                    self.index.lock().unwrap().done = n;
                }
                out
            })
            .collect();

        // Codex titles live in each install's session_index.jsonl (last entry per id wins).
        let mut titles: HashMap<String, HashMap<String, String>> = HashMap::new();
        for s in srcs.iter().filter(|s| s.tool == "codex") {
            let mut map = HashMap::new();
            let _ = parse::for_each_line(&s.root.join("session_index.jsonl"), |l| {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(l) {
                    if let (Some(id), Some(t)) = (v["id"].as_str(), v["thread_name"].as_str()) {
                        map.insert(id.to_string(), t.to_string());
                    }
                }
            });
            titles.insert(s.key.clone(), map);
        }

        // Projects: one git-root lookup per distinct folder, in parallel (each is a few stats over 9P).
        let roots: HashMap<String, Option<PathBuf>> = srcs
            .iter()
            .map(|s| (s.key.clone(), s.distro_root.clone()))
            .collect();
        let wanted: HashSet<(Option<String>, Option<String>, String)> = results
            .iter()
            .map(|(_, _, s)| (s.distro.clone(), s.meta.cwd.clone(), s.source.clone()))
            .collect();
        let missing: Vec<_> = {
            let pc = self.project_cache.lock().unwrap();
            wanted
                .into_iter()
                .filter(|(d, c, _)| !pc.contains_key(&(d.clone(), c.clone())))
                .collect()
        };
        let found: Vec<_> = missing
            .par_iter()
            .map(|(d, c, src)| {
                (
                    (d.clone(), c.clone()),
                    projects::detect(c.as_deref(), roots.get(src).and_then(|r| r.as_deref())),
                )
            })
            .collect();
        let pc = {
            let mut pc = self.project_cache.lock().unwrap();
            pc.extend(found);
            let mut pc = pc.clone();
            projects::adopt_orphans(&mut pc);
            pc
        };

        let mut cache = HashMap::with_capacity(results.len());
        let mut list = Vec::with_capacity(results.len());
        for (k, c, mut s) in results {
            s.project = pc
                .get(&(s.distro.clone(), s.meta.cwd.clone()))
                .cloned()
                .unwrap_or_default();
            if s.meta.tool == "codex" {
                s.meta.title = titles
                    .get(&s.source)
                    .and_then(|m| m.get(&s.meta.id).cloned())
                    .or_else(|| s.meta.first_prompt.clone())
                    .unwrap_or_else(|| "(empty session)".into());
            }
            cache.insert(k, c);
            list.push(s);
        }
        // A handed-over session opens with Switchboard's long prompt; name it after the original.
        let originals: HashMap<String, String> = list
            .iter()
            .map(|s| (s.meta.id.clone(), s.meta.title.clone()))
            .collect();
        for s in list.iter_mut() {
            let from = s.meta.handed_from.as_ref().and_then(|id| originals.get(id));
            if let (Some(orig), None) = (from, &s.meta.custom_title) {
                if s.meta.title.starts_with(crate::handover::MARKER)
                    || s.meta.title == "(empty session)"
                {
                    s.meta.title = format!("{orig} (continued)");
                }
            }
        }
        list.sort_by(|a, b| b.mtime.total_cmp(&a.mtime));
        write_json(&self.path("index-cache.json"), &cache);
        *self.meta_cache.lock().unwrap() = cache;
        *self.sources.write().unwrap() = srcs;
        *self.sessions.write().unwrap() = list;
        *self.live_cache.lock().unwrap() = None;
        {
            let mut p = self.index.lock().unwrap();
            p.running = false;
            p.done = p.total;
            p.last_run = Some(now_ms());
        }
        self.building.store(false, Ordering::SeqCst);
        self.build_text_index();
    }

    /// Extracts what you and the assistant wrote (no tool output) for sessions that changed.
    pub fn build_text_index(&self) {
        if self.text_building.swap(true, Ordering::SeqCst) {
            return;
        }
        let sessions = self.sessions.read().unwrap().clone();
        let todo: Vec<&Session> = {
            let text = self.text.read().unwrap();
            sessions
                .iter()
                .filter(|s| {
                    text.get(&s.file.to_string_lossy().into_owned())
                        .map(|e| e.sig.as_str())
                        != Some(&s.sig())
                })
                .collect()
        };
        *self.text_index.lock().unwrap() = Progress {
            running: true,
            done: 0,
            total: todo.len(),
            last_run: None,
        };
        let done = AtomicUsize::new(0);
        let fresh: Vec<(String, TextEntry)> = todo
            .par_iter()
            .filter_map(|s| {
                let msgs = if s.meta.tool == "claude" {
                    parse::claude_transcript(&s.file)
                } else {
                    parse::codex_transcript(&s.file)
                };
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_multiple_of(10) {
                    self.text_index.lock().unwrap().done = n;
                }
                let msgs: Vec<(u8, Option<String>, String)> = msgs
                    .ok()?
                    .into_iter()
                    .filter(|m| m.role == "user" || m.role == "assistant")
                    .map(|m| {
                        (
                            u8::from(m.role == "assistant"),
                            m.ts,
                            parse::clip(&m.text, MSG_CAP),
                        )
                    })
                    .collect();
                let lower = msgs.iter().map(|m| m.2.to_lowercase()).collect();
                Some((
                    s.file.to_string_lossy().into_owned(),
                    TextEntry {
                        sig: s.sig(),
                        msgs,
                        lower,
                    },
                ))
            })
            .collect();
        let live: HashSet<String> = sessions
            .iter()
            .map(|s| s.file.to_string_lossy().into_owned())
            .collect();
        let changed = {
            let mut text = self.text.write().unwrap();
            let before = text.len();
            text.retain(|k, _| live.contains(k));
            let dropped = before != text.len();
            let added = !fresh.is_empty();
            text.extend(fresh);
            dropped || added
        };
        if changed {
            write_json(&self.path("text-cache.json"), &*self.text.read().unwrap());
        }
        {
            let mut p = self.text_index.lock().unwrap();
            p.running = false;
            p.done = p.total;
            p.last_run = Some(now_ms());
        }
        self.text_building.store(false, Ordering::SeqCst);
    }

    /// Sessions whose messages contain every term, best first, with up to 3 snippets each.
    pub fn search(&self, q: &str) -> (Vec<Hit>, Vec<String>) {
        let terms = parse_terms(q);
        if terms.is_empty() {
            return (vec![], terms);
        }
        let sessions = self.sessions.read().unwrap();
        let text = self.text.read().unwrap();
        let mut results: Vec<Hit> = sessions
            .par_iter()
            .filter_map(|s| {
                let e = text.get(&s.file.to_string_lossy().into_owned())?;
                let mut seen = vec![false; terms.len()];
                let (mut hits, mut snippets) = (0, Vec::new());
                for (i, low) in e.lower.iter().enumerate() {
                    let mut msg_hit = false;
                    for (ti, t) in terms.iter().enumerate() {
                        let Some(at) = low.find(t.as_str()) else {
                            continue;
                        };
                        seen[ti] = true;
                        if !msg_hit && snippets.len() < 3 {
                            let (role, ts, orig) = &e.msgs[i];
                            // Offsets from the lowercased text only line up when lowercasing kept the length.
                            let src = if orig.len() == low.len() { orig } else { low };
                            snippets.push(Snippet {
                                role: if *role == 1 { "assistant" } else { "user" },
                                ts: ts.clone(),
                                text: snippet(src, at, t.len()),
                            });
                        }
                        msg_hit = true;
                        hits += low.matches(t.as_str()).count();
                    }
                }
                seen.iter().all(|x| *x).then(|| Hit {
                    source: s.source.clone(),
                    id: s.meta.id.clone(),
                    hits,
                    snippets,
                })
            })
            .collect();
        results.sort_by_key(|h| std::cmp::Reverse(h.hits));
        results.truncate(400);
        (results, terms)
    }

    pub fn drop_text(&self, file: &Path) {
        self.text
            .write()
            .unwrap()
            .remove(&file.to_string_lossy().into_owned());
    }

    /// Running Claude sessions, from `<.claude>/sessions/<pid>.json` with a liveness check
    /// (WSL: \\wsl.localhost\<distro>\proc\<pid>; Windows: the process table). Cached for 5s.
    pub fn live(&self) -> HashMap<String, Live> {
        let mut cache = self.live_cache.lock().unwrap();
        if let Some((at, map)) = cache.as_ref() {
            if at.elapsed().as_secs() < 5 {
                return map.clone();
            }
        }
        let mut map = HashMap::new();
        for src in self
            .sources
            .read()
            .unwrap()
            .iter()
            .filter(|s| s.tool == "claude")
        {
            for f in std::fs::read_dir(src.root.join("sessions"))
                .into_iter()
                .flatten()
                .flatten()
            {
                if f.path().extension().is_none_or(|e| e != "json") {
                    continue;
                }
                let Ok(v) = serde_json::from_slice::<serde_json::Value>(
                    &std::fs::read(f.path()).unwrap_or_default(),
                ) else {
                    continue;
                };
                let (Some(pid), Some(sid)) = (v["pid"].as_u64(), v["sessionId"].as_str()) else {
                    continue;
                };
                let alive = match &src.distro_root {
                    Some(root) => root.join("proc").join(pid.to_string()).exists(),
                    None => windows_pid_alive(pid),
                };
                if alive {
                    map.insert(
                        format!("{}:{}", src.key, sid),
                        Live {
                            pid,
                            status: v["status"].as_str().map(String::from),
                            name: v["name"].as_str().map(String::from),
                        },
                    );
                }
            }
        }
        *cache = Some((Instant::now(), map.clone()));
        map
    }

    /// Token usage and plan limits across all sessions.
    pub fn usage_summary(&self) -> usage::Summary {
        let sessions = self.sessions.read().unwrap();
        let inputs: Vec<usage::Input> = sessions
            .iter()
            .map(|s| usage::Input {
                tool: &s.meta.tool,
                id: &s.meta.id,
                remote: s.remote,
                agent: s.meta.agent,
                project_key: &s.project.key,
                project_name: &s.project.name,
                project_path: &s.project.path,
                title: &s.meta.title,
                key: s.key(),
                usage: &s.usage,
            })
            .collect();
        usage::summarize(&inputs, (now_ms() / 1000.0) as i64)
    }

    pub fn find(&self, source: &str, id: &str) -> Result<Session, String> {
        if !parse::is_uuid(id) {
            return Err("Bad session id".into());
        }
        self.sessions
            .read()
            .unwrap()
            .iter()
            .find(|s| s.source == source && s.meta.id == id)
            .cloned()
            .ok_or_else(|| "Session not found; try Rescan".into())
    }
}
