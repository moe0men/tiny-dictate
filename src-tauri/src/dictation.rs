//! The recognition worker: microphone audio in, live text and clipboard out.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use tinyasr::{Event, Models, Session};

use crate::audio::{self, StreamResampler};
use crate::inject::{self, SyncOutcome, Typist};
use crate::overlay;
use crate::state::{AppShared, Phase, TextUpdate, emit_text, lock, set_status};
use crate::text::Transcript;

const MAX_THREADS: usize = 4;
const WORKER_POLL: Duration = Duration::from_millis(12);

#[derive(Debug)]
pub enum WorkerCmd {
    Start {
        language: String,
        silence_timeout_secs: u64,
    },
    Stop,
}

#[derive(Clone, Debug)]
pub struct ModelPaths {
    pub asr: PathBuf,
    pub vad: PathBuf,
}

/// Loads the models once and keeps the worker alive for the whole process lifetime.
///
/// # Errors
///
/// Returns a message when the recognition thread cannot be spawned.
pub fn spawn(shared: Arc<AppShared>, paths: ModelPaths) -> Result<Sender<WorkerCmd>, String> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("tiny-dictate-asr".to_owned())
        .spawn(move || worker_main(shared, receiver, paths))
        .map_err(|error| format!("не удалось запустить поток распознавания: {error}"))?;
    Ok(sender)
}

fn worker_main(shared: Arc<AppShared>, receiver: Receiver<WorkerCmd>, paths: ModelPaths) {
    let mut models = match Models::load_file(&paths.asr, &paths.vad) {
        Ok(models) => models,
        Err(error) => {
            *lock(&shared.worker_tx) = None;
            set_status(
                &shared,
                Phase::Error,
                Some(format!(
                    "не удалось загрузить модель распознавания: {error}"
                )),
                false,
            );
            return;
        }
    };
    let threads = thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .clamp(1, MAX_THREADS);
    models.set_threads(threads);
    set_status(&shared, Phase::Idle, None, false);

    loop {
        match receiver.recv() {
            Ok(WorkerCmd::Start {
                language,
                silence_timeout_secs,
            }) => {
                record_session(&shared, &models, &receiver, &language, silence_timeout_secs);
            }
            Ok(WorkerCmd::Stop) => {}
            Err(_) => break,
        }
    }

    *lock(&shared.worker_tx) = None;
}

fn record_session(
    shared: &AppShared,
    models: &Models,
    receiver: &Receiver<WorkerCmd>,
    language: &str,
    silence_timeout_secs: u64,
) {
    let mut session = match Session::new(models, language, tinyasr::Options::default()) {
        Ok(session) => session,
        Err(error) => {
            fail(shared, format!("не удалось начать распознавание: {error}"));
            return;
        }
    };

    let (audio_tx, audio_rx) = mpsc::channel::<Vec<f32>>();
    let capture = match audio::start_capture(audio_tx) {
        Ok(capture) => capture,
        Err(error) => {
            fail(shared, error);
            return;
        }
    };
    let mut resampler = match StreamResampler::new(capture.sample_rate) {
        Ok(resampler) => resampler,
        Err(error) => {
            drop(capture);
            fail(shared, error);
            return;
        }
    };

    let mut typist = Typist::start();
    let mut live_typing = typist.is_some();
    set_status(shared, Phase::Recording, None, live_typing);

    let mut transcript = Transcript::default();
    let mut last_full = String::new();
    let mut last_activity = Instant::now();
    let timeout = Duration::from_secs(silence_timeout_secs.clamp(5, 10));

    'recording: loop {
        let mut drained = 0_u32;
        loop {
            if drained >= 32 {
                break;
            }
            match audio_rx.try_recv() {
                Ok(chunk) => {
                    drained += 1;
                    let resampled = resampler.push(&chunk);
                    if resampled.is_empty() {
                        continue;
                    }
                    let events = session.push(&resampled);
                    apply_events(
                        shared,
                        &mut transcript,
                        &mut last_full,
                        &mut last_activity,
                        &mut typist,
                        &mut live_typing,
                        events,
                    );
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        match receiver.recv_timeout(WORKER_POLL) {
            Ok(WorkerCmd::Stop) => break 'recording,
            Ok(WorkerCmd::Start { .. }) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break 'recording,
        }

        if last_activity.elapsed() >= timeout {
            break 'recording;
        }
    }

    drop(capture);
    set_status(shared, Phase::Finishing, None, false);

    let tail = resampler.flush();
    if !tail.is_empty() {
        let events = session.push(&tail);
        apply_events(
            shared,
            &mut transcript,
            &mut last_full,
            &mut last_activity,
            &mut typist,
            &mut live_typing,
            events,
        );
    }
    let finish_events = session.finish();
    apply_events(
        shared,
        &mut transcript,
        &mut last_full,
        &mut last_activity,
        &mut typist,
        &mut live_typing,
        finish_events,
    );
    transcript.finish();

    let final_text = transcript.render().full();
    emit_text(
        shared,
        TextUpdate {
            committed: final_text.clone(),
            partial: String::new(),
        },
    );
    if let Some(typist) = typist.as_mut() {
        let _ = typist.sync(&final_text);
    }

    let outcome = if final_text.is_empty() {
        Ok("Речь не распознана".to_owned())
    } else {
        inject::copy_to_clipboard(&final_text)
            .map(|()| "Текст скопирован в буфер обмена".to_owned())
    };

    if let Err(error) = overlay::hide_overlay(&shared.app) {
        eprintln!("overlay: {error}");
    }
    match outcome {
        Ok(message) => set_status(shared, Phase::Idle, Some(message), false),
        Err(error) => set_status(shared, Phase::Error, Some(error), false),
    }
}

fn fail(shared: &AppShared, message: String) {
    if let Err(error) = overlay::hide_overlay(&shared.app) {
        eprintln!("overlay: {error}");
    }
    set_status(shared, Phase::Error, Some(message), false);
}

fn apply_events(
    shared: &AppShared,
    transcript: &mut Transcript,
    last_full: &mut String,
    last_activity: &mut Instant,
    typist: &mut Option<Typist>,
    live_typing: &mut bool,
    events: Vec<Event>,
) {
    if events.is_empty() {
        return;
    }
    for event in events {
        transcript.apply(event);
    }

    let rendered = transcript.render();
    let full = rendered.full();
    if full == *last_full {
        return;
    }
    *last_full = full.clone();
    *last_activity = Instant::now();

    emit_text(
        shared,
        TextUpdate {
            committed: rendered.committed,
            partial: rendered.partial,
        },
    );

    let Some(current) = typist.as_mut() else {
        return;
    };
    if current.sync(&full) == SyncOutcome::Lost {
        *typist = None;
        if *live_typing {
            *live_typing = false;
            if lock(&shared.status).phase == Phase::Recording {
                set_status(shared, Phase::Recording, None, false);
            }
        }
    }
}
