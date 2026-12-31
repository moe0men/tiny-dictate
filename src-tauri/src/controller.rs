//! Start and stop transitions shared by the hotkey thread and the UI.

use std::sync::Arc;

use crate::dictation::WorkerCmd;
use crate::overlay;
use crate::state::{AppShared, Phase, TextUpdate, emit_text, lock, set_status};
use crate::translation::TranslationConfig;
use crate::tray;

/// Starts recording from idle, stops an active recording, and ignores presses while busy.
pub fn toggle(shared: &Arc<AppShared>) {
    let _guard = lock(&shared.control);
    let phase = lock(&shared.status).phase;
    match phase {
        Phase::Recording => stop(shared),
        Phase::Idle | Phase::Error => {
            if let Err(error) = start(shared) {
                fail(shared, &error);
            }
        }
        Phase::Loading | Phase::Finishing => {}
    }
}

fn start(shared: &Arc<AppShared>) -> Result<(), String> {
    let settings = lock(&shared.settings).clone();
    let translation = TranslationConfig::from_settings(&settings);
    let phase = lock(&shared.status).phase;
    let worker = lock(&shared.worker_tx).clone().ok_or_else(|| {
        if phase == Phase::Loading {
            "модель ещё загружается".to_owned()
        } else {
            "распознавание недоступно".to_owned()
        }
    })?;

    tray::hide_menu(&shared.app);
    overlay::show_overlay(&shared.app, &settings)?;
    emit_text(shared, TextUpdate::default());
    set_status(shared, Phase::Recording, None, false);
    worker
        .send(WorkerCmd::Start {
            microphone: settings.microphone.clone(),
            silence_timeout_secs: settings.silence_timeout_secs,
            translation,
        })
        .map_err(|_| "обработчик распознавания недоступен".to_owned())
}

fn stop(shared: &Arc<AppShared>) {
    let worker = lock(&shared.worker_tx).clone();
    set_status(shared, Phase::Finishing, None, false);
    let Some(worker) = worker else {
        fail(shared, "обработчик распознавания недоступен");
        return;
    };
    if worker.send(WorkerCmd::Stop).is_err() {
        fail(shared, "обработчик распознавания недоступен");
    }
}

fn fail(shared: &Arc<AppShared>, message: &str) {
    if let Err(error) = overlay::hide_overlay(&shared.app) {
        eprintln!("overlay: {error}");
    }
    set_status(shared, Phase::Error, Some(message.to_owned()), false);
}
