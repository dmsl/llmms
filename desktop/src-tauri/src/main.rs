// No console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod models;
mod p2p;

use agent_tools::{Approval, Workspace};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tauri::{async_runtime::spawn_blocking, AppHandle, State, Url, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};
use tauri_plugin_opener::OpenerExt;

/// The folder the agent works in. Only the native folder picker can set it, so
/// the page cannot point the tools anywhere else.
#[derive(Default)]
struct Open(Mutex<Option<Arc<Workspace>>>);

fn current(open: &State<'_, Open>) -> Result<Arc<Workspace>, String> {
    open.0.lock().unwrap().clone().ok_or_else(|| "No project folder is open".into())
}

#[tauri::command]
async fn agent_open_folder(app: AppHandle, open: State<'_, Open>) -> Result<Option<String>, String> {
    let picked = spawn_blocking(move || app.dialog().file().blocking_pick_folder())
        .await
        .map_err(|e| e.to_string())?;
    let Some(folder) = picked else { return Ok(None) };
    let workspace = Workspace::new(folder.into_path().map_err(|e| e.to_string())?)?;
    let shown = workspace.root().display().to_string();
    *open.0.lock().unwrap() = Some(Arc::new(workspace));
    Ok(Some(shown))
}

#[tauri::command]
fn agent_close_folder(open: State<'_, Open>) {
    *open.0.lock().unwrap() = None;
}

#[tauri::command]
fn agent_info(open: State<'_, Open>) -> Value {
    serde_json::json!({
        "folder": current(&open).ok().map(|w| w.root().display().to_string()),
        "system": std::env::consts::OS,
        "tools": agent_tools::definitions(),
    })
}

#[tauri::command]
async fn agent_run(app: AppHandle, open: State<'_, Open>, name: String, args: Value) -> Result<String, String> {
    let workspace = current(&open)?;
    spawn_blocking(move || {
        // Asked here, in a native window, so that nothing running in the page
        // can approve a change or a command on the user's behalf.
        if let Approval::Ask { text, remember } = workspace.approval(&name, &args)? {
            // "Deny" sits where closing the window also leads.
            let buttons = match remember {
                Some(label) => MessageDialogButtons::YesNoCancelCustom("Allow once".into(), label.into(), "Deny".into()),
                None => MessageDialogButtons::OkCancelCustom("Allow once".into(), "Deny".into()),
            };
            let pressed = app
                .dialog()
                .message(text)
                .title("ChatUCY agent")
                .kind(MessageDialogKind::Warning)
                .buttons(buttons)
                .blocking_show_with_result();
            // Anything unexpected counts as "Deny".
            match pressed {
                MessageDialogResult::Custom(label) if label == "Allow once" => {}
                MessageDialogResult::Custom(label) if Some(label.as_str()) == remember => workspace.remember(&name, &args),
                _ => return Err("The user did not allow this.".into()),
            }
        }
        workspace.run(&name, &args)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The window only ever shows the app. Links to the web open in the browser.
fn is_app(url: &Url) -> bool {
    matches!(url.scheme(), "tauri" | "about" | "blob" | "data") || url.host_str() == Some("tauri.localhost")
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Open::default())
        .manage(p2p::Running::default())
        .manage(models::Downloads::default())
        .invoke_handler(tauri::generate_handler![
            agent_open_folder, agent_close_folder, agent_info, agent_run, p2p::p2p_start, p2p::p2p_get, p2p::p2p_set,
            models::my_models, models::network_models, models::search_models, models::model_files, models::download_model,
            models::copy_model, models::stop_download, models::discard_download, models::share_model, models::remove_model
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            WebviewWindowBuilder::from_config(app.handle(), &app.config().app.windows[0])?
                .on_navigation(move |url| {
                    if is_app(url) {
                        return true;
                    }
                    if matches!(url.scheme(), "http" | "https" | "mailto") {
                        let _ = handle.opener().open_url(url.as_str(), None::<&str>);
                    }
                    false
                })
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running ChatUCY");
}
