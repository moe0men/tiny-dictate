//! Shared runtime state and the events the frontend listens to.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::custom_commands::{CustomCommand, ToggleStates};
use crate::dictation::WorkerCmd;
use crate::hotkey::Registration as HotkeyRegistration;
use crate::settings::Settings;
use crate::update::{PendingUpdate, UpdateState};
use crate::wake::WakeCmd;

pub const EVENT_STATE: &str = "dictation:state";
pub const EVENT_TEXT: &str = "dictation:text";
pub const EVENT_SETTINGS: &str = "dictation:settings";

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Loading,
    Idle,
    Recording,
    Finishing,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppStatus {
    pub phase: Phase,
    pub message: Option<String>,
    pub live_typing: bool,
    pub hotkey_error: Option<String>,
}

impl AppStatus {
    #[must_use]
    pub fn loading() -> Self {
        Self {
            phase: Phase::Loading,
            message: None,
            live_typing: false,
            hotkey_error: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TextUpdate {
    pub committed: String,
    pub partial: String,
    /// Present while live translation mode shows the source above and the
    /// translated text below.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation: Option<TranslationUpdate>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TranslationUpdate {
    pub source: String,
    pub translated: String,
}

pub struct AppShared {
    pub app: AppHandle,
    pub config_dir: PathBuf,
    pub settings: Mutex<Settings>,
    /// User-defined voice commands loaded from `custom_commands.json`.
    pub custom_commands: Mutex<Vec<CustomCommand>>,
    /// In-memory toggle state for commands; resets on every app start.
    pub command_toggles: Mutex<ToggleStates>,
    pub status: Mutex<AppStatus>,
    /// Serializes start/stop transitions from the hotkey thread and the UI.
    pub control: Mutex<()>,
    /// Serializes settings edits, including hotkey re-registration and its rollback.
    pub settings_edit: Mutex<()>,
    /// Serializes custom command edits and their atomic file write.
    pub commands_edit: Mutex<()>,
    pub hotkey: Mutex<Option<HotkeyRegistration>>,
    pub worker_tx: Mutex<Option<Sender<WorkerCmd>>>,
    pub wake_tx: Mutex<Option<Sender<WakeCmd>>>,
    pub update: Mutex<UpdateState>,
    pub pending_update: Mutex<Option<PendingUpdate>>,
}

pub fn emit_status(shared: &AppShared, status: &AppStatus) {
    if let Err(error) = shared.app.emit(EVENT_STATE, status) {
        eprintln!("event {EVENT_STATE}: {error}");
    }
}

pub fn set_status(shared: &AppShared, phase: Phase, message: Option<String>, live_typing: bool) {
    let payload = {
        let mut status = lock(&shared.status);
        status.phase = phase;
        status.message = message;
        status.live_typing = live_typing;
        status.clone()
    };
    emit_status(shared, &payload);
    crate::tray::reflect_phase(&shared.app, payload.phase);
}

pub fn set_hotkey_error(shared: &AppShared, error: Option<String>) {
    let payload = {
        let mut status = lock(&shared.status);
        status.hotkey_error = error;
        status.clone()
    };
    emit_status(shared, &payload);
}

pub fn emit_text(shared: &AppShared, text: TextUpdate) {
    if let Err(error) = shared.app.emit(EVENT_TEXT, text) {
        eprintln!("event {EVENT_TEXT}: {error}");
    }
}

pub fn emit_settings(shared: &AppShared, settings: &Settings) {
    if let Err(error) = shared.app.emit(EVENT_SETTINGS, settings) {
        eprintln!("event {EVENT_SETTINGS}: {error}");
    }
}
