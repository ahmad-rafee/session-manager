// Switchboard: browse, search, resume and clean up Claude Code and Codex sessions
// stored on Windows and in WSL distros.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod handover;
mod parse;
mod projects;
mod sources;
mod store;
mod usage;

use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use store::{SessionView, Store};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};

type St<'a> = State<'a, Arc<Store>>;

/// Runs blocking work off the UI thread.
async fn blocking<T: Send + 'static>(
    store: &Arc<Store>,
    f: impl FnOnce(&Store) -> T + Send + 'static,
) -> Result<T, String> {
    let s = store.clone();
    tauri::async_runtime::spawn_blocking(move || f(&s))
        .await
        .map_err(|e| e.to_string())
}

fn views(store: &Store, list: &[store::Session]) -> Vec<Value> {
    let live = store.live();
    let now = store::now_ms();
    list.iter()
        .map(|s| {
            json!(SessionView {
                s,
                live: live.get(&s.key()).cloned(),
                recent: now - s.mtime < 180_000.0
            })
        })
        .collect()
}

#[tauri::command]
async fn list_sessions(store: St<'_>) -> Result<Value, String> {
    blocking(&store, |st| {
        let sessions = st.sessions.read().unwrap().clone();
        json!({
            "sessions": views(st, &sessions),
            "index": *st.index.lock().unwrap(),
            "textIndex": *st.text_index.lock().unwrap(),
        })
    })
    .await
}

#[tauri::command]
async fn reindex(store: St<'_>) -> Result<(), String> {
    blocking(&store, |st| st.build_index()).await
}

#[tauri::command]
async fn usage(store: St<'_>) -> Result<Value, String> {
    blocking(&store, |st| {
        serde_json::to_value(st.usage_summary()).unwrap_or_default()
    })
    .await
}

#[tauri::command]
async fn search(store: St<'_>, q: String) -> Result<Value, String> {
    blocking(&store, move |st| {
        let t0 = Instant::now();
        let (results, terms) = st.search(&q);
        json!({ "results": results, "terms": terms, "tookMs": t0.elapsed().as_millis() as u64, "textIndex": *st.text_index.lock().unwrap() })
    })
    .await
}

#[tauri::command]
async fn transcript(store: St<'_>, source: String, id: String) -> Result<Value, String> {
    blocking(&store, move |st| {
        let s = st.find(&source, &id)?;
        let msgs = if s.meta.tool == "claude" { parse::claude_transcript(&s.file) } else { parse::codex_transcript(&s.file) }
            .map_err(|e| e.to_string())?;
        Ok(json!({ "session": views(st, std::slice::from_ref(&s))[0], "messages": msgs, "resume": actions::resume_command(&s), "cwd": s.meta.cwd }))
    })
    .await?
}

#[tauri::command]
async fn launch(store: St<'_>, source: String, id: String) -> Result<actions::Launched, String> {
    blocking(&store, move |st| actions::launch(&st.find(&source, &id)?)).await?
}

#[tauri::command]
async fn handover(
    store: St<'_>,
    source: String,
    id: String,
    note: String,
) -> Result<handover::HandedOver, String> {
    blocking(&store, move |st| {
        handover::handover(st, &st.find(&source, &id)?, &note)
    })
    .await?
}

#[tauri::command]
async fn rename(
    store: St<'_>,
    source: String,
    id: String,
    title: String,
) -> Result<String, String> {
    blocking(&store, move |st| {
        actions::rename(st, &st.find(&source, &id)?, &title)
    })
    .await?
}

#[tauri::command]
async fn trash(store: St<'_>, source: String, id: String) -> Result<(), String> {
    blocking(&store, move |st| {
        actions::trash(st, &st.find(&source, &id)?)
    })
    .await?
}

#[derive(Deserialize)]
struct Key {
    source: String,
    id: String,
}

#[tauri::command]
async fn trash_many(store: St<'_>, items: Vec<Key>) -> Result<Value, String> {
    blocking(&store, move |st| {
        let results: Vec<Value> = items
            .iter()
            .map(|k| {
                match st
                    .find(&k.source, &k.id)
                    .and_then(|s| actions::trash(st, &s))
                {
                    Ok(()) => json!({ "source": k.source, "id": k.id, "ok": true }),
                    Err(e) => json!({ "source": k.source, "id": k.id, "ok": false, "error": e }),
                }
            })
            .collect();
        json!({ "results": results })
    })
    .await
}

#[tauri::command]
async fn trash_list(store: St<'_>) -> Result<Vec<actions::TrashItem>, String> {
    blocking(&store, actions::trash_list).await
}

#[tauri::command]
async fn trash_restore(store: St<'_>, stored: String) -> Result<(), String> {
    blocking(&store, move |st| {
        actions::restore(st, &stored)?;
        st.build_index();
        Ok(())
    })
    .await?
}

#[tauri::command]
async fn trash_purge(store: St<'_>, stored: String) -> Result<(), String> {
    blocking(&store, move |st| actions::purge(st, &stored)).await?
}

fn show_main(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn rescan(app: &AppHandle) {
    let st = app.state::<Arc<Store>>().inner().clone();
    std::thread::spawn(move || st.build_index());
}

/// Versions before the rename kept their data (caches, trash, settings, window state) in
/// `local.sessionmanager.desktop`. Move it to the new folder once, before anything opens it.
fn migrate_old_data_dir() {
    let Some(base) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) else {
        return;
    };
    let (old, new) = (
        base.join("local.sessionmanager.desktop"),
        base.join("local.switchboard.desktop"),
    );
    if old.is_dir() && !new.exists() {
        let _ = std::fs::rename(&old, &new);
    }
}

fn main() {
    migrate_old_data_dir();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app)
        }))
        .setup(|app| {
            let data_dir = app.path().app_local_data_dir()?;
            let store = Arc::new(Store::new(data_dir));
            app.manage(store.clone());

            // Load caches, index, then pick up new and changed sessions every minute.
            std::thread::spawn(move || {
                store.load_caches();
                loop {
                    store.build_index();
                    std::thread::sleep(Duration::from_secs(60));
                }
            });

            let open = MenuItem::with_id(app, "open", "Open Switchboard", true, None::<&str>)?;
            let rescan_item =
                MenuItem::with_id(app, "rescan", "Rescan sessions", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &rescan_item, &sep, &quit])?;
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("Switchboard")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main(app),
                    "rescan" => rescan(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the app in the tray, so the index stays warm.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_sessions,
            reindex,
            search,
            usage,
            transcript,
            launch,
            handover,
            rename,
            trash,
            trash_many,
            trash_list,
            trash_restore,
            trash_purge
        ])
        .run(tauri::generate_context!())
        .expect("failed to start Switchboard");
}
