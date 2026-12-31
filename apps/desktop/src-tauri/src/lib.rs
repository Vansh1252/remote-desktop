use std::sync::{Mutex, MutexGuard, PoisonError};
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

/// Locks `m` even if a panic poisoned it: the data (an engine handle, a few flags) stays valid, and a
/// poisoned lock would otherwise turn every later command, and the window's close button, into a panic.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn status(h: Option<&Host>) -> HostStatus {
    match h {
        Some(h) => HostStatus {
            hosting: true,
            token: h.token(),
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

/// The UI keeps the unattended password, the login token and the device key sealed (`seal`); the engine needs
/// them in the clear.
fn opened(mut opts: HostOptions) -> Result<HostOptions, String> {
    opts.password = opts.password.as_deref().map(host::unseal).transpose()?;
    if let Some(a) = &mut opts.account {
        a.token = host::unseal(&a.token)?;
        a.device_seed = host::unseal(&a.device_seed)?;
    }
    Ok(opts)
}

#[tauri::command]
async fn start_hosting(app: AppHandle, opts: HostOptions) -> Result<HostStatus, String> {
    blocking(move || {
        let opts = opened(opts)?;
        let state = app.state::<AppState>();
        if let Some(h) = &*lock(&state.host) {
            h.update_options(opts)?;
            return Ok(status(Some(h)));
        }
        // Started without holding the lock (binding ports and listing addresses takes a while),
        // so status polls and the window's close button never wait on it.
        let a = app.clone();
        let host = Host::start(host::DEFAULT_PORT, opts, *lock(&state.perms), move |ev| {
            if matches!(ev, HostEvent::Stopped) {
                return stop_and_tell(&a); // a Linux desktop took the screen back
            }
            if matches!(ev, HostEvent::Request { .. }) {
                show_main(&a);
            }
            _ = a.emit("host-event", ev);
        })?;
        let loser = {
            let mut slot = lock(&state.host);
            if slot.is_some() {
                Some(host) // a concurrent start won; ours shuts down below, outside the lock
            } else {
                // Permissions changed while we were starting reached nobody: apply the latest.
                host.set_permissions(*lock(&state.perms));
                *slot = Some(host);
                None
            }
        };
        drop(loser);
        Ok(status(lock(&state.host).as_ref()))
    })
    .await
}

#[tauri::command]
fn update_host_options(state: State<AppState>, opts: HostOptions) -> Result<(), String> {
    let opts = opened(opts)?;
    match &*lock(&state.host) {
        Some(h) => h.update_options(opts),
        None => host::validate_options(opts).map(drop),
    }
}

/// Stops sharing; true if it was on. Blocks (joins the engine's threads), so call it off the UI thread.
fn stop(state: &AppState) -> bool {
    let old = lock(&state.host).take();
    let was = old.is_some();
    drop(old); // outside the lock
    was
}

/// Stops sharing for a reason the UI doesn't know of, in the background, and tells it.
fn stop_and_tell(app: &AppHandle) {
    let app = app.clone();
    _ = tauri::async_runtime::spawn_blocking(move || {
        if stop(&app.state::<AppState>()) {
            _ = app.emit("host-event", HostEvent::Stopped);
        }
    });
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
    status(lock(&state.host).as_ref())
}

#[tauri::command]
fn disconnect_viewer(state: State<AppState>) {
    if let Some(h) = &*lock(&state.host) {
        h.disconnect_viewer();
    }
}

#[tauri::command]
fn respond_request(state: State<AppState>, id: u32, accept: bool) {
    if let Some(h) = &*lock(&state.host) {
        h.respond(id, accept);
    }
}

#[tauri::command]
fn set_permissions(state: State<AppState>, perms: Perms) {
    *lock(&state.perms) = perms;
    if let Some(h) = &*lock(&state.host) {
        h.set_permissions(perms);
    }
}

#[tauri::command]
fn send_chat(state: State<AppState>, text: String) {
    if let Some(h) = &*lock(&state.host) {
        h.send_chat(&text);
    }
}

#[tauri::command]
async fn discover() -> Vec<Peer> {
    tauri::async_runtime::spawn_blocking(|| host::discover(host::DISCOVER_TIMEOUT)).await.unwrap_or_default()
}

/// Passwords the UI saves (localStorage) go through these: see host::seal.
#[tauri::command]
fn seal(text: String) -> Result<String, String> {
    host::seal(&text)
}

#[tauri::command]
fn unseal(text: String) -> Result<String, String> {
    host::unseal(&text)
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
        let program = match std::env::consts::OS {
            "windows" => "explorer",
            "macos" => "open",
            _ => "xdg-open",
        };
        // GDK_BACKEND: only meant for our own window (see `run`).
        std::process::Command::new(program).arg(&dir).env_remove("GDK_BACKEND").spawn().map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // An X11 window on Wayland desktops too: only of those can the engine tell that a guest is about to click
    // our own window (host/src/x11.rs). `*`: without Xwayland, whatever there is.
    #[cfg(target_os = "linux")]
    if std::env::var_os("GDK_BACKEND").is_none() {
        // SAFETY: nothing else runs yet.
        unsafe { std::env::set_var("GDK_BACKEND", "x11,*") };
    }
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
                        "stop" => stop_and_tell(&app),
                        "quit" => {
                            _ = tauri::async_runtime::spawn_blocking(move || {
                                stop(&app.state::<AppState>()); // release held keys, stop capture first
                                app.exit(0);
                            })
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left, button_state: MouseButtonState::Up, ..
                    } = ev
                    {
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
            // Closing while sharing hides to the tray instead of ending the session. Many Linux desktops have
            // no tray to come back from: there it minimizes.
            if let WindowEvent::CloseRequested { api, .. } = ev
                && lock(&w.state::<AppState>().host).is_some()
            {
                api.prevent_close();
                _ = if cfg!(target_os = "linux") { w.minimize() } else { w.hide() };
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
            seal,
            unseal,
            clipboard_read,
            clipboard_write,
            save_screenshot,
            open_folder,
        ])
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|_app, _ev| {
            // A click on the Dock icon brings the window back that closing hid.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _ev {
                show_main(_app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_survives_poisoning() {
        let m = Mutex::new(Perms::default());
        _ = std::panic::catch_unwind(|| {
            let _g = m.lock().unwrap();
            panic!("poison it");
        });
        assert!(m.is_poisoned());
        lock(&m).control = true;
        assert!(lock(&m).control);
    }
}
