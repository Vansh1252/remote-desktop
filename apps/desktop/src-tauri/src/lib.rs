use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use host::{ApprovalRequest, Host, HostEvent, HostOptions, Online, Peer, Perms, SessionInfo};
use serde::Serialize;
use tauri::ipc::{InvokeBody, Request};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_log::RotationStrategy;

/// Log file size before it rotates (the plugin's default is 40 KB).
const MAX_LOG_FILE: u128 = 1 << 20;
/// Rotated log files kept next to the current one.
const KEEP_LOGS: usize = 3;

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
    pending: Option<ApprovalRequest>,
    session: Option<SessionInfo>,
}

fn status(h: Option<&Host>) -> HostStatus {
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

/// Runs `f` on a blocking thread. Sync commands run on the UI thread, so anything that binds
/// sockets, joins threads or touches the disk or clipboard would freeze the window.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_hosting(app: AppHandle, opts: HostOptions) -> Result<HostStatus, String> {
    blocking(move || {
        let state = app.state::<AppState>();
        if let Some(h) = &*state.host.lock().unwrap() {
            h.update_options(opts)?;
            return Ok(status(Some(h)));
        }
        // Started without holding the lock (binding ports and listing addresses takes a while),
        // so status polls and the window's close button never wait on it.
        let a = app.clone();
        let host = Host::start(host::DEFAULT_PORT, opts, *state.perms.lock().unwrap(), move |ev| {
            if matches!(ev, HostEvent::Request { .. }) {
                show_main(&a);
            }
            _ = a.emit("host-event", ev);
        })?;
        let loser = {
            let mut slot = state.host.lock().unwrap();
            if slot.is_some() {
                Some(host) // a concurrent start won; ours shuts down below, outside the lock
            } else {
                // Permissions changed while we were starting reached nobody: apply the latest.
                host.set_permissions(*state.perms.lock().unwrap());
                *slot = Some(host);
                None
            }
        };
        drop(loser);
        Ok(status(state.host.lock().unwrap().as_ref()))
    })
    .await
}

#[tauri::command]
fn update_host_options(state: State<AppState>, opts: HostOptions) -> Result<(), String> {
    match &*state.host.lock().unwrap() {
        Some(h) => h.update_options(opts),
        None => host::validate_options(opts).map(drop),
    }
}

/// Stops sharing; true if it was on. Blocks (joins the engine's threads), so call it off the UI thread.
fn stop(state: &AppState) -> bool {
    let old = state.host.lock().unwrap().take();
    let was = old.is_some();
    drop(old); // outside the lock
    was
}

#[tauri::command]
async fn stop_hosting(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        stop(&app.state::<AppState>());
        Ok(())
    })
    .await
}

#[tauri::command]
fn host_status(state: State<AppState>) -> HostStatus {
    status(state.host.lock().unwrap().as_ref())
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
    tauri::async_runtime::spawn_blocking(|| host::discover(host::DISCOVER_TIMEOUT)).await.unwrap_or_default()
}

#[tauri::command]
fn device_name() -> String {
    host::device_name()
}

#[derive(Serialize)]
struct ClipboardRead {
    seq: u32,
    text: Option<String>,
}

/// Polled by the viewer: `text` is read (and shipped over IPC) only when the clipboard changed
/// since `since`, the `seq` of the caller's previous read.
#[tauri::command]
async fn clipboard_read(since: Option<u32>) -> Result<ClipboardRead, String> {
    blocking(move || {
        let seq = host::clipboard_seq();
        let text = if seq.is_some() && seq == since { None } else { host::clipboard_text() };
        Ok(ClipboardRead { seq: seq.unwrap_or(0), text })
    })
    .await
}

#[tauri::command]
async fn clipboard_write(text: String) -> Result<(), String> {
    blocking(move || host::set_clipboard_text(&text)).await
}

fn screenshots_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app.path().picture_dir().map_err(|e| e.to_string())?.join("RemoteDesk"))
}

/// The PNG arrives as the raw invoke body (`invoke('save_screenshot', bytes)`), not base64 JSON.
#[tauri::command]
async fn save_screenshot(app: AppHandle, request: Request<'_>) -> Result<String, String> {
    let InvokeBody::Raw(png) = request.body() else {
        return Err("expected the PNG bytes as the request body".into());
    };
    if !png.starts_with(b"\x89PNG") {
        return Err("not a PNG image".into());
    }
    let png = png.clone(); // the body is borrowed; the write happens on another thread
    blocking(move || {
        let dir = screenshots_dir(&app)?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // ponytail: unix-ms timestamp in the name; a local date-time needs a tz crate.
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let path = dir.join(format!("screenshot-{ms}.png"));
        std::fs::write(&path, png).map_err(|e| e.to_string())?;
        Ok(path.to_string_lossy().into_owned())
    })
    .await
}

#[tauri::command]
async fn open_folder(app: AppHandle, which: String) -> Result<(), String> {
    let dir = match which.as_str() {
        "received" => host::received_dir(),
        "screenshots" => screenshots_dir(&app)?,
        _ => return Err(format!("unknown folder {which:?}")),
    };
    blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::process::Command::new("explorer").arg(&dir).spawn().map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // The release build has no console: engine logs go to a rotated file in the app's log dir
        // (%LOCALAPPDATA%\com.remotedesktop.app\logs). webrtc-rs is chatty below Warn.
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Warn)
                .level_for("host", log::LevelFilter::Info)
                .max_file_size(MAX_LOG_FILE)
                .rotation_strategy(RotationStrategy::KeepSome(KEEP_LOGS))
                .build(),
        )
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
                .on_menu_event(|app, ev| {
                    // Stopping joins the engine's threads: never on the UI thread.
                    let app = app.clone();
                    match ev.id().as_ref() {
                        "show" => show_main(&app),
                        "stop" => _ = tauri::async_runtime::spawn_blocking(move || {
                            if stop(&app.state::<AppState>()) {
                                _ = app.emit("host-event", HostEvent::Stopped);
                            }
                        }),
                        "quit" => _ = tauri::async_runtime::spawn_blocking(move || {
                            stop(&app.state::<AppState>()); // release held keys, stop capture first
                            app.exit(0);
                        }),
                        _ => {}
                    }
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
