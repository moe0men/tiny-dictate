//! TinyDictate: local Windows dictation powered by tinyasr.

mod audio;
mod autostart;
mod controller;
mod custom_commands;
mod dictation;
mod hotkey;
mod inject;
mod overlay;
mod portable;
mod settings;
mod sound;
mod state;
mod text;
mod translation;
mod tray;
mod update;
mod wake;
mod windows;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager, State, WindowEvent};

use crate::custom_commands::{CustomCommand, ToggleStates};
use crate::dictation::ModelPaths;
use crate::hotkey::HotkeySpec;
use crate::settings::Settings;
use crate::sound::CustomSounds;
use crate::state::{
    AppShared, AppStatus, Phase, emit_settings, lock, set_hotkey_error, set_status,
};
use crate::update::UpdateState;
use crate::wake::WakeCmd;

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
            list_microphones,
            hide_tray_menu,
            quit_app,
            get_autostart,
            set_autostart,
            get_update_state,
            check_for_updates,
            install_update,
            get_custom_commands,
            set_custom_commands,
            get_custom_sounds,
            preview_sound,
            set_custom_sound,
            reset_custom_sound
        ])
        .setup(|app| {
            if let Err(error) = setup_app(app) {
                return Err(std::io::Error::other(error).into());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "tray" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    WindowEvent::Focused(false) => tray::on_focus_lost(window.app_handle()),
                    _ => {}
                }
            }
        })
        .run(tauri::generate_context!())
}

fn setup_app(app: &tauri::App) -> Result<(), String> {
    let handle = app.handle().clone();
    let config_dir = config_dir(&handle)?;
    let settings = Settings::load(&config_dir);
    let commands = custom_commands::load(&config_dir);
    let initial_update = update::initial_state();
    let shared = Arc::new(AppShared {
        app: handle.clone(),
        config_dir,
        settings: Mutex::new(settings.clone()),
        custom_commands: Mutex::new(commands),
        command_toggles: Mutex::new(ToggleStates::default()),
        status: Mutex::new(AppStatus::loading()),
        control: Mutex::new(()),
        settings_edit: Mutex::new(()),
        commands_edit: Mutex::new(()),
        hotkey: Mutex::new(None),
        worker_tx: Mutex::new(None),
        wake_tx: Mutex::new(None),
        update: Mutex::new(initial_update),
        pending_update: Mutex::new(None),
    });
    app.manage(shared.clone());

    windows::create(app)?;
    overlay::setup(&handle)?;
    overlay::configure(&handle, &settings)?;
    tray::setup(&handle)?;

    match model_paths(&handle) {
        Ok(paths) => {
            match wake::spawn(shared.clone(), paths.clone()) {
                Ok(worker) => {
                    *lock(&shared.wake_tx) = Some(worker);
                }
                Err(error) => eprintln!("wake: {error}"),
            }
            match dictation::spawn(shared.clone(), paths) {
                Ok(worker) => {
                    *lock(&shared.worker_tx) = Some(worker);
                }
                Err(error) => set_status(&shared, Phase::Error, Some(error), false),
            }
            notify_wake(&shared, &settings);
        }
        Err(error) => set_status(&shared, Phase::Error, Some(error), false),
    }

    if let Err(error) = update::spawn_periodic_check(shared.clone()) {
        eprintln!("update timer: {error}");
    }

    let spec = HotkeySpec::parse(&settings.hotkey).unwrap_or_default();
    if let Err(error) = hotkey::apply(&shared, &spec) {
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
        if let Some(data_dir) = portable::data_dir() {
            return Ok(data_dir);
        }
        let mut candidates = Vec::new();
        if let Ok(dir) = app.path().app_config_dir() {
            candidates.push(dir);
        }
        if let Ok(dir) = app.path().app_local_data_dir() {
            candidates.push(dir);
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join("Temp").join("TinyDictate"));
        }
        candidates.push(std::env::temp_dir().join("TinyDictate"));
        if let Some(data) = std::env::var_os("ProgramData") {
            candidates.push(PathBuf::from(data).join("TinyDictate"));
        }

        let mut failures = Vec::new();
        for candidate in candidates {
            match writable_settings_dir(&candidate) {
                Ok(()) => return Ok(candidate),
                Err(error) => failures.push(format!("{}: {error}", candidate.display())),
            }
        }
        Err(format!(
            "не удалось создать папку настроек. Проверены пути: {}",
            failures.join("; ")
        ))
    }
}

#[cfg(not(debug_assertions))]
fn writable_settings_dir(dir: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let probe = dir.join(format!(".write-test-{}", std::process::id()));
    std::fs::write(&probe, b"").map_err(|error| error.to_string())?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

fn model_paths(app: &AppHandle) -> Result<ModelPaths, String> {
    const ASR: &str = "models/en-ru-uk.tzf";
    const VAD: &str = "models/silero_vad.onnx";
    const LID: &str = "models/tinylid.bin";
    const TRANSLATION: &str = "models/translation";

    let dev_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("models");
    let resource_translation = app
        .path()
        .resolve(TRANSLATION, BaseDirectory::Resource)
        .ok()
        .map(|dir| translation::TranslationPaths::from_dir(&dir))
        .filter(translation::TranslationPaths::all_exist);
    let dev_translation = translation::TranslationPaths::from_dir(&dev_dir.join("translation"));
    let translation =
        resource_translation.or_else(|| dev_translation.all_exist().then_some(dev_translation));

    if let (Ok(asr), Ok(vad), Ok(lid)) = (
        app.path().resolve(ASR, BaseDirectory::Resource),
        app.path().resolve(VAD, BaseDirectory::Resource),
        app.path().resolve(LID, BaseDirectory::Resource),
    ) && asr.is_file()
        && vad.is_file()
        && lid.is_file()
    {
        return Ok(ModelPaths {
            asr,
            vad,
            lid,
            translation,
        });
    }

    let asr = dev_dir.join("en-ru-uk.tzf");
    let vad = dev_dir.join("silero_vad.onnx");
    let lid = dev_dir.join("tinylid.bin");
    if asr.is_file() && vad.is_file() && lid.is_file() {
        return Ok(ModelPaths {
            asr,
            vad,
            lid,
            translation,
        });
    }

    Err("файлы моделей не найдены. Выполните npm run fetch-models перед сборкой.".to_owned())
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
    let _edit = lock(&shared.settings_edit);
    let new_spec = HotkeySpec::parse(&settings.hotkey)?;
    let normalized = settings.normalized();
    let previous = lock(&shared.settings).clone();
    let previous_spec = HotkeySpec::parse(&previous.hotkey).unwrap_or_default();
    let needs_registration = new_spec != previous_spec || lock(&shared.hotkey).is_none();

    if needs_registration && let Err(error) = hotkey::apply(&shared, &new_spec) {
        // If the previous hotkey is still registered, the error belongs to the
        // attempted change, not to the active combination.
        if lock(&shared.hotkey).is_some() {
            set_hotkey_error(&shared, None);
        } else {
            set_hotkey_error(&shared, Some(error.clone()));
        }
        return Err(error);
    }
    if let Err(error) = normalized.save(&shared.config_dir) {
        if needs_registration && let Err(revert_error) = hotkey::apply(&shared, &previous_spec) {
            eprintln!("settings: cannot restore the previous hotkey: {revert_error}");
        }
        return Err(error);
    }

    *lock(&shared.settings) = normalized.clone();
    let voice_changed = previous.voice_activation_enabled != normalized.voice_activation_enabled
        || previous.microphone != normalized.microphone
        || previous.voice_activation_phrases != normalized.voice_activation_phrases;
    if let Err(error) = overlay::configure(&shared.app, &normalized) {
        eprintln!("settings: cannot update the overlay: {error}");
    }
    if voice_changed {
        notify_wake(&shared, &normalized);
    }
    if lock(&shared.hotkey).is_some() {
        set_hotkey_error(&shared, None);
    }
    emit_settings(&shared, &normalized);
    Ok(normalized)
}

fn notify_wake(shared: &AppShared, settings: &Settings) {
    let Some(worker) = lock(&shared.wake_tx).clone() else {
        return;
    };
    if worker
        .send(WakeCmd::Configure {
            enabled: settings.voice_activation_enabled,
            microphone: settings.microphone.clone(),
            phrases: wake::parse_wake_phrases(&settings.voice_activation_phrases),
        })
        .is_err()
    {
        eprintln!("wake: обработчик голосовой активации недоступен");
    }
}

#[tauri::command]
fn list_microphones() -> Result<Vec<String>, String> {
    audio::input_devices()
}

#[tauri::command]
fn hide_tray_menu(app: AppHandle) {
    tray::hide_menu(&app);
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
fn get_autostart() -> bool {
    autostart::is_enabled()
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<(), String> {
    autostart::set_enabled(enabled)
}

#[tauri::command]
fn get_update_state(shared: State<'_, Arc<AppShared>>) -> UpdateState {
    lock(&shared.update).clone()
}

#[tauri::command]
fn check_for_updates(shared: State<'_, Arc<AppShared>>) {
    update::request_check(shared.inner(), true);
}

#[tauri::command]
fn install_update(shared: State<'_, Arc<AppShared>>) -> Result<(), String> {
    update::request_install(shared.inner())
}

#[tauri::command]
fn get_custom_commands(shared: State<'_, Arc<AppShared>>) -> Vec<CustomCommand> {
    lock(&shared.custom_commands).clone()
}

#[tauri::command]
fn set_custom_commands(
    shared: State<'_, Arc<AppShared>>,
    commands: Vec<CustomCommand>,
) -> Result<Vec<CustomCommand>, String> {
    let _edit = lock(&shared.commands_edit);
    let normalized = custom_commands::validate(commands)?;
    custom_commands::save(&shared.config_dir, &normalized)?;
    {
        let current = lock(&shared.custom_commands);
        lock(&shared.command_toggles).retain_matching(&current, &normalized);
    }
    *lock(&shared.custom_commands) = normalized.clone();
    Ok(normalized)
}

#[tauri::command]
fn get_custom_sounds(shared: State<'_, Arc<AppShared>>) -> CustomSounds {
    sound::custom_sounds(&shared.config_dir)
}

#[tauri::command]
fn preview_sound(shared: State<'_, Arc<AppShared>>, slot: String) -> Result<(), String> {
    let slot = sound::parse_slot(&slot)?;
    sound::preview(shared.inner(), slot)
}

#[tauri::command]
fn set_custom_sound(
    shared: State<'_, Arc<AppShared>>,
    slot: String,
    file_name: String,
    bytes: Vec<u8>,
) -> Result<CustomSounds, String> {
    let slot = sound::parse_slot(&slot)?;
    sound::import_custom(&shared.config_dir, slot, &file_name, &bytes)
}

#[tauri::command]
fn reset_custom_sound(
    shared: State<'_, Arc<AppShared>>,
    slot: String,
) -> Result<CustomSounds, String> {
    let slot = sound::parse_slot(&slot)?;
    sound::reset_custom(&shared.config_dir, slot)
}

/// Handles the helper mode used by portable self-updates before Tauri starts.
#[must_use]
pub fn run_update_helper() -> Option<i32> {
    let args: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    update::helper_main(&args)
}
