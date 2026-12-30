//! TinyDictate: local Windows dictation powered by tinyasr.

mod audio;
mod controller;
mod dictation;
mod hotkey;
mod inject;
mod overlay;
mod settings;
mod state;
mod text;
mod tray;
mod windows;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager, State, WindowEvent};

use crate::dictation::ModelPaths;
use crate::settings::Settings;
use crate::state::{
    AppShared, AppStatus, Phase, emit_settings, lock, set_hotkey_error, set_status,
};

/// Builds and runs the desktop application.
///
/// # Errors
///
/// Returns a Tauri error when the runtime cannot start.
pub fn run() -> tauri::Result<()> {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_settings,
            set_settings,
            get_status,
            toggle_dictation
        ])
        .setup(|app| {
            if let Err(error) = setup_app(app) {
                return Err(std::io::Error::other(error).into());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main"
                && let WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
}

fn setup_app(app: &tauri::App) -> Result<(), String> {
    let handle = app.handle().clone();
    let config_dir = config_dir(&handle)?;
    let settings = Settings::load(&config_dir);
    let shared = Arc::new(AppShared {
        app: handle.clone(),
        config_dir,
        settings: Mutex::new(settings.clone()),
        status: Mutex::new(AppStatus::loading()),
        control: Mutex::new(()),
        worker_tx: Mutex::new(None),
    });
    app.manage(shared.clone());

    windows::create(app)?;
    overlay::setup(&handle)?;
    overlay::configure(&handle, &settings)?;
    tray::setup(&handle)?;

    match model_paths(&handle) {
        Ok(paths) => match dictation::spawn(shared.clone(), paths) {
            Ok(worker) => {
                *lock(&shared.worker_tx) = Some(worker);
            }
            Err(error) => set_status(&shared, Phase::Error, Some(error), false),
        },
        Err(error) => set_status(&shared, Phase::Error, Some(error), false),
    }

    if let Err(error) = hotkey::spawn(handle) {
        set_hotkey_error(&shared, Some(error));
    }
    Ok(())
}

fn config_dir(app: &AppHandle) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    {
        let _ = app;
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("dev-config");
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("не удалось создать папку настроек: {error}"))?;
        Ok(dir)
    }

    #[cfg(not(debug_assertions))]
    {
        if let Ok(dir) = app.path().app_config_dir() {
            if std::fs::create_dir_all(&dir).is_ok() {
                return Ok(dir);
            }
        }
        let fallback = std::env::temp_dir().join("TinyDictate");
        std::fs::create_dir_all(&fallback)
            .map_err(|error| format!("не удалось создать папку настроек: {error}"))?;
        Ok(fallback)
    }
}

fn model_paths(app: &AppHandle) -> Result<ModelPaths, String> {
    const ASR: &str = "models/en-ru-uk.tzf";
    const VAD: &str = "models/silero_vad.onnx";

    if let (Ok(asr), Ok(vad)) = (
        app.path().resolve(ASR, BaseDirectory::Resource),
        app.path().resolve(VAD, BaseDirectory::Resource),
    ) && asr.is_file()
        && vad.is_file()
    {
        return Ok(ModelPaths { asr, vad });
    }

    let dev_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("models");
    let asr = dev_dir.join("en-ru-uk.tzf");
    let vad = dev_dir.join("silero_vad.onnx");
    if asr.is_file() && vad.is_file() {
        return Ok(ModelPaths { asr, vad });
    }

    Err("файлы модели не найдены. Выполните npm run fetch-models перед сборкой.".to_owned())
}

#[tauri::command]
fn get_settings(shared: State<'_, Arc<AppShared>>) -> Settings {
    lock(&shared.settings).clone()
}

#[tauri::command]
fn get_status(shared: State<'_, Arc<AppShared>>) -> AppStatus {
    lock(&shared.status).clone()
}

#[tauri::command]
fn set_settings(shared: State<'_, Arc<AppShared>>, settings: Settings) -> Result<Settings, String> {
    let normalized = settings.normalized();
    normalized.save(&shared.config_dir)?;
    *lock(&shared.settings) = normalized.clone();
    let overlay_result = overlay::configure(&shared.app, &normalized);
    emit_settings(&shared, &normalized);
    overlay_result?;
    Ok(normalized)
}

#[tauri::command]
fn toggle_dictation(shared: State<'_, Arc<AppShared>>) {
    let shared = shared.inner().clone();
    controller::toggle(&shared);
}
