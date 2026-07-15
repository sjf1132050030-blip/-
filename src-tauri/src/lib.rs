mod audio_capture;
mod ffmpeg;
mod media;
mod recorder;
mod settings;

use parking_lot::Mutex;
use recorder::{LastOptions, Recorder, RecorderStatus, StartOptions};
use settings::{load_settings, save_settings, AppSettings};
use std::sync::Arc;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, WindowEvent,
};

struct AppState {
    recorder: Arc<Recorder>,
    settings: Mutex<AppSettings>,
    last_opts: LastOptions,
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> AppSettings {
    state.settings.lock().clone()
}

#[tauri::command]
fn update_settings(state: State<'_, AppState>, settings: AppSettings) -> Result<AppSettings, String> {
    save_settings(&settings)?;
    *state.settings.lock() = settings.clone();
    Ok(settings)
}

#[tauri::command]
fn check_ffmpeg() -> serde_json::Value {
    let available = ffmpeg::ffmpeg_available();
    let path = ffmpeg::find_ffmpeg().map(|p| p.to_string_lossy().to_string());
    serde_json::json!({
        "available": available,
        "path": path,
    })
}

#[tauri::command]
fn get_status(state: State<'_, AppState>) -> RecorderStatus {
    state.recorder.status()
}

#[tauri::command]
async fn start_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    opts: StartOptions,
) -> Result<RecorderStatus, String> {
    let settings = state.settings.lock().clone();
    *state.last_opts.0.lock() = Some(opts.clone());
    state.recorder.start(&settings, opts).await?;
    let status = state.recorder.status();
    let _ = app.emit("recorder-status", &status);
    Ok(status)
}

#[tauri::command]
async fn pause_recording(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<RecorderStatus, String> {
    state.recorder.pause().await?;
    let status = state.recorder.status();
    let _ = app.emit("recorder-status", &status);
    Ok(status)
}

#[tauri::command]
async fn resume_recording(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<RecorderStatus, String> {
    let settings = state.settings.lock().clone();
    let opts = state
        .last_opts
        .0
        .lock()
        .clone()
        .ok_or_else(|| "缺少录制参数".to_string())?;
    state.recorder.resume(&settings, &opts).await?;
    let status = state.recorder.status();
    let _ = app.emit("recorder-status", &status);
    Ok(status)
}

#[tauri::command]
async fn stop_recording(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let path = state.recorder.stop().await?;
    let status = state.recorder.status();
    let _ = app.emit("recorder-status", &status);
    let _ = app.emit("recording-saved", path.clone());
    Ok(serde_json::json!({ "path": path, "status": status }))
}

#[tauri::command]
async fn list_media(state: State<'_, AppState>) -> Result<Vec<media::MediaItem>, String> {
    let dir = state.settings.lock().save_dir.clone();
    media::list_recordings(&dir).await
}

#[tauri::command]
async fn trim_media(
    input: String,
    start_secs: f64,
    end_secs: f64,
    output: Option<String>,
) -> Result<String, String> {
    media::trim_video(&input, start_secs, end_secs, output).await
}

#[tauri::command]
async fn delete_media(path: String) -> Result<(), String> {
    media::delete_media(&path).await
}

#[tauri::command]
fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn open_save_dir(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let dir = state.settings.lock().save_dir.clone();
    let _ = std::fs::create_dir_all(&dir);
    app.opener()
        .open_path(dir, None::<&str>)
        .map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let settings = load_settings();
    let _ = std::fs::create_dir_all(&settings.save_dir);

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(AppState {
            recorder: Arc::new(Recorder::default()),
            settings: Mutex::new(settings),
            last_opts: LastOptions::default(),
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            update_settings,
            check_ffmpeg,
            get_status,
            start_recording,
            pause_recording,
            resume_recording,
            stop_recording,
            list_media,
            trim_media,
            delete_media,
            open_path,
            open_save_dir,
        ])
        .setup(|app| {
            // System tray menu
            let show_i = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let rec_i = MenuItem::with_id(app, "toggle_rec", "开始/停止录制", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &rec_i, &quit_i])?;

            let _tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .tooltip("轻录屏")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                    "toggle_rec" => {
                        let _ = app.emit("hotkey-toggle", ());
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                })
                .build(app)?;

            // Minimize to tray: hide on close request instead of exit
            if let Some(win) = app.get_webview_window("main") {
                let app_handle = app.handle().clone();
                win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        if let Some(w) = app_handle.get_webview_window("main") {
                            let _ = w.hide();
                        }
                    }
                });
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
