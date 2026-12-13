//! Things the UI can do to a session: resume it in a terminal, rename it, trash and restore it.

use crate::sources::{distro_root, linux_to_unc, no_window};
use crate::store::{now_ms, Session, SessionView, Store};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn resume_command(s: &Session) -> String {
    if s.meta.tool == "claude" {
        format!("claude --resume {}", s.meta.id)
    } else {
        format!("codex resume {}", s.meta.id)
    }
}

#[derive(Serialize)]
pub struct Launched {
    pub cmd: String,
    pub cwd: Option<String>,
}

/// Opens Windows Terminal in the session's folder and resumes it, in WSL or Windows.
pub fn launch(s: &Session) -> Result<Launched, String> {
    if s.remote {
        return Err("This session was started from the Claude desktop app over SSH; resume it from the desktop app.".into());
    }
    let cmd = resume_command(s);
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
        // `-e` runs bash directly; `wsl.exe --` would re-parse the command through another shell.
        // Windows Terminal treats ';' as a tab separator, so chain with || and && instead.
        wt.args(["wsl.exe", "-d", &distro, "--cd", &cwd, "-e", "bash", "-lic"])
            .arg(format!("{cmd} || true && exec bash"));
        Some(cwd)
    } else {
        let cwd = s.meta.cwd.clone().filter(|c| Path::new(c).is_dir());
        if let Some(c) = &cwd {
            wt.args(["-d", c]);
        }
        wt.args(["cmd.exe", "/k", &cmd]);
        cwd
    };
    no_window(&mut wt)
        .spawn()
        .map_err(|e| format!("Couldn't start Windows Terminal ({e}). Copy the command instead."))?;
    Ok(Launched { cmd, cwd })
}

fn iso_now() -> String {
    let ms = now_ms() as i64;
    let (secs, millis) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        sod % 3600 / 60,
        sod % 60
    )
}

fn append_line(path: &Path, value: serde_json::Value) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    writeln!(f, "{value}").map_err(|e| e.to_string())
}

/// Saves the title where the tool itself keeps it, so the CLI shows it too.
pub fn rename(store: &Store, s: &Session, title: &str) -> Result<String, String> {
    let title: String = crate::parse::one_line(title).chars().take(200).collect();
    if title.is_empty() {
        return Err("Title is empty".into());
    }
    if s.meta.tool == "claude" {
        if store.live().contains_key(&s.key()) {
            return Err("Session is running; rename it from inside Claude with /rename.".into());
        }
        append_line(
            &s.file,
            serde_json::json!({ "type": "custom-title", "customTitle": title, "sessionId": s.meta.id }),
        )?;
    } else {
        let root = store
            .sources
            .read()
            .unwrap()
            .iter()
            .find(|x| x.key == s.source)
            .map(|x| x.root.clone())
            .ok_or("Source not found")?;
        let index = root.join("session_index.jsonl");
        if !index.exists() {
            std::fs::write(&index, "").map_err(|e| e.to_string())?;
        }
        append_line(
            &index,
            serde_json::json!({ "id": s.meta.id, "thread_name": title, "updated_at": iso_now() }),
        )?;
    }
    for x in store
        .sessions
        .write()
        .unwrap()
        .iter_mut()
        .filter(|x| x.source == s.source && x.meta.id == s.meta.id)
    {
        x.meta.title = title.clone();
        if x.meta.tool == "claude" {
            x.meta.custom_title = Some(title.clone());
        }
    }
    Ok(title)
}

// ---------- trash ----------

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TrashItem {
    pub trashed_at: f64,
    pub original: String,
    pub stored: String,
    pub meta: serde_json::Value,
}

fn trash_manifest(store: &Store) -> PathBuf {
    store.data_dir.join("trash.json")
}

pub fn trash_list(store: &Store) -> Vec<TrashItem> {
    let mut items: Vec<TrashItem> = std::fs::read(trash_manifest(store))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // Items trashed before the rename point into the old data folder, which has since moved.
    for it in &mut items {
        if let Some(i) = it.stored.find("local.sessionmanager.desktop") {
            let moved = format!(
                "{}local.switchboard.desktop{}",
                &it.stored[..i],
                &it.stored[i + "local.sessionmanager.desktop".len()..]
            );
            if !Path::new(&it.stored).exists() && Path::new(&moved).exists() {
                it.stored = moved;
            }
        }
    }
    items
}

fn save_trash(store: &Store, items: &[TrashItem]) -> Result<(), String> {
    std::fs::create_dir_all(&store.data_dir).map_err(|e| e.to_string())?;
    std::fs::write(
        trash_manifest(store),
        serde_json::to_vec_pretty(items).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())
}

/// Rename when possible; WSL → Windows is a different volume, so copy and delete.
fn move_file(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to).map_err(|e| e.to_string())?;
    std::fs::remove_file(from).map_err(|e| {
        let _ = std::fs::remove_file(to);
        e.to_string()
    })
}

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn trash(store: &Store, s: &Session) -> Result<(), String> {
    if store.live().contains_key(&s.key()) {
        return Err("Session is running; stop it first.".into());
    }
    let name = s
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dest = store
        .data_dir
        .join("trash")
        .join(safe_name(&s.source))
        .join(format!("{}-{name}", now_ms() as u64));
    move_file(&s.file, &dest)?;
    let mut items = trash_list(store);
    items.insert(
        0,
        TrashItem {
            trashed_at: now_ms(),
            original: s.file.to_string_lossy().into_owned(),
            stored: dest.to_string_lossy().into_owned(),
            meta: serde_json::to_value(SessionView {
                s,
                live: None,
                recent: false,
            })
            .unwrap_or_default(),
        },
    );
    save_trash(store, &items)?;
    store
        .sessions
        .write()
        .unwrap()
        .retain(|x| !(x.source == s.source && x.meta.id == s.meta.id));
    store.drop_text(&s.file);
    Ok(())
}

pub fn restore(store: &Store, stored: &str) -> Result<(), String> {
    let mut items = trash_list(store);
    let i = items
        .iter()
        .position(|x| x.stored == stored)
        .ok_or("Not in trash")?;
    let original = PathBuf::from(&items[i].original);
    if original.exists() {
        return Err("A file already exists at the original path".into());
    }
    move_file(Path::new(stored), &original)?;
    items.remove(i);
    save_trash(store, &items)
}

/// Deletes for good: one item, or everything with "*".
pub fn purge(store: &Store, stored: &str) -> Result<(), String> {
    let mut keep = Vec::new();
    for x in trash_list(store) {
        if stored == "*" || x.stored == stored {
            let _ = std::fs::remove_file(&x.stored);
        } else {
            keep.push(x);
        }
    }
    save_trash(store, &keep)
}
