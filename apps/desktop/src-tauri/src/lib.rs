use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use host::{Host, HostEvent, HostOptions, Online, Peer, Perms, Request, SessionInfo};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

#[derive(Default)]
struct AppState {
    host: Mutex<Option<Host>>,
    /// Kept here so they survive stop/start ("applies to the current and later sessions").
    perms: Mutex<Perms>,
}

#[derive(Serialize)]
struct HostStatus {
    hosting: bool,
    token: String,
    addresses: Vec<String>,
    port: u16,
    device_name: String,
    online: Online,
    pending: Option<Request>,
    session: Option<SessionInfo>,
}

fn status(h: &Option<Host>) -> HostStatus {
    match h {
        Some(h) => HostStatus {
            hosting: true,
            token: h.token.clone(),
            addresses: h.addresses.clone(),
            port: h.port,
            device_name: h.options().device_name,
            online: h.online(),
            pending: h.pending(),
            session: h.session(),
        },
        None => HostStatus {
            hosting: false,
            token: String::new(),
            addresses: vec![],
            port: 0,
            device_name: host::device_name(),
            online: Online::default(),
            pending: None,
            session: None,
        },
    }
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        _ = w.show();
        _ = w.unminimize();
        _ = w.set_focus();
    }
}

#[tauri::command]
fn start_hosting(app: AppHandle, state: State<AppState>, opts: HostOptions) -> Result<HostStatus, String> {
    let mut h = state.host.lock().unwrap();
    match &*h {
        Some(host) => host.update_options(opts)?,
        None => {
            let app = app.clone();
            let host = Host::start(host::DEFAULT_PORT, opts, move |ev| {
                if matches!(ev, HostEvent::Request { .. }) {
                    show_main(&app);
                }
                _ = app.emit("host-event", ev);
            })?;
            host.set_permissions(*state.perms.lock().unwrap());
            *h = Some(host);
        }
    }
    Ok(status(&h))
}

#[tauri::command]
fn update_host_options(state: State<AppState>, opts: HostOptions) -> Result<(), String> {
    match &*state.host.lock().unwrap() {
        Some(h) => h.update_options(opts),
        None => host::validate_options(opts).map(drop),
    }
}

fn stop(state: &AppState) {
    let old = state.host.lock().unwrap().take();
    drop(old); // joins the engine threads outside the lock
}

#[tauri::command]
fn stop_hosting(state: State<AppState>) {
    stop(&state);
}

#[tauri::command]
fn host_status(state: State<AppState>) -> HostStatus {
    status(&state.host.lock().unwrap())
}

#[tauri::command]
fn disconnect_viewer(state: State<AppState>) {
    if let Some(h) = &*state.host.lock().unwrap() {
        h.disconnect_viewer();
    }
}

#[tauri::command]
fn respond_request(state: State<AppState>, accept: bool) {
    if let Some(h) = &*state.host.lock().unwrap() {
        h.respond(accept);
    }
}

#[tauri::command]
fn set_permissions(state: State<AppState>, perms: Perms) {
    *state.perms.lock().unwrap() = perms;
    if let Some(h) = &*state.host.lock().unwrap() {
        h.set_permissions(perms);
    }
}

#[tauri::command]
fn send_chat(state: State<AppState>, text: String) {
    if let Some(h) = &*state.host.lock().unwrap() {
        h.send_chat(&text);
    }
}

#[tauri::command]
async fn discover() -> Vec<Peer> {
    tauri::async_runtime::spawn_blocking(|| host::discover(Duration::from_millis(1200))).await.unwrap_or_default()
}

#[tauri::command]
fn device_name() -> String {
    host::device_name()
}

#[tauri::command]
fn clipboard_read() -> String {
    host::clipboard_text()
}

#[tauri::command]
fn clipboard_write(text: String) -> Result<(), String> {
    host::set_clipboard_text(&text)
}

fn screenshots_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app.path().picture_dir().map_err(|e| e.to_string())?.join("RemoteDesk"))
}

#[tauri::command]
fn save_screenshot(app: AppHandle, png_base64: String) -> Result<String, String> {
    let b64 = png_base64.split_once(',').map_or(png_base64.as_str(), |(_, d)| d); // tolerate a data: URL
    let png = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|e| e.to_string())?;
    if !png.starts_with(b"\x89PNG") {
        return Err("not a PNG image".into());
    }
    let dir = screenshots_dir(&app)?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // ponytail: unix-ms timestamp in the name; a local date-time needs a tz crate.
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("screenshot-{ms}.png"));
    std::fs::write(&path, png).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
fn open_folder(app: AppHandle, which: String) -> Result<(), String> {
    let dir = match which.as_str() {
        "received" => host::received_dir(),
        "screenshots" => screenshots_dir(&app)?,
        _ => return Err(format!("unknown folder {which:?}")),
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer").arg(&dir).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            let menu = Menu::with_items(
                app,
                &[
                    &MenuItem::with_id(app, "show", "Show RemoteDesk", true, None::<&str>)?,
                    &MenuItem::with_id(app, "stop", "Stop sharing", true, None::<&str>)?,
                    &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
                ],
            )?;
            let mut tray = TrayIconBuilder::new()
                .tooltip("RemoteDesk")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, ev| match ev.id().as_ref() {
                    "show" => show_main(app),
                    "stop" => stop(&app.state::<AppState>()),
                    "quit" => {
                        stop(&app.state::<AppState>()); // release held keys, stop capture first
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                        show_main(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        .on_window_event(|w, ev| {
            // Closing while sharing hides to the tray instead of ending the session.
            if let WindowEvent::CloseRequested { api, .. } = ev
                && w.state::<AppState>().host.lock().unwrap().is_some()
            {
                api.prevent_close();
                _ = w.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            start_hosting,
            update_host_options,
            stop_hosting,
            host_status,
            disconnect_viewer,
            respond_request,
            set_permissions,
            send_chat,
            discover,
            device_name,
            clipboard_read,
            clipboard_write,
            save_screenshot,
            open_folder,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
