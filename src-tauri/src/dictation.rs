//! The recognition worker: microphone audio in, live text and clipboard out.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use tinyasr::lid::Model as LanguageModel;
use tinyasr::{Event, Models, Session};

use crate::audio::{self, StreamResampler};
use crate::inject::{self, SyncOutcome, Typist};
use crate::overlay;
use crate::state::{AppShared, Phase, TextUpdate, emit_text, lock, set_status};
use crate::text::Transcript;
use crate::translation::{
    self, TranslationConfig, TranslationEngine, TranslationOutcome, TranslationPaths,
};

const MAX_THREADS: usize = 4;
const WORKER_POLL: Duration = Duration::from_millis(12);
const LID_FIRST_SAMPLES: usize = 16_000;
const LID_RETRY_SAMPLES: usize = 8_000;
const LID_ENGLISH_CONFIDENCE: f32 = 0.35;
const LID_RUSSIAN_CONFIDENCE: f32 = 0.5;
const LID_MAX_SAMPLES: usize = 20 * 16_000;
const INITIAL_LANGUAGE: &str = "ru";
const ENGLISH_LANGUAGE: &str = "en";
const SUPPORTED_LANGUAGES: [&str; 2] = ["ru", "en"];

#[derive(Debug)]
pub enum WorkerCmd {
    Start {
        microphone: Option<String>,
        silence_timeout_secs: u64,
        translation: Option<TranslationConfig>,
    },
    Stop,
}

#[derive(Clone, Debug)]
pub struct ModelPaths {
    pub asr: PathBuf,
    pub vad: PathBuf,
    pub lid: PathBuf,
    pub translation: Option<TranslationPaths>,
}

/// Detects the spoken language once per recording, restricted to Russian and English.
struct LanguageDetector<'a> {
    model: LanguageModel,
    candidates: Vec<&'a str>,
}

impl<'a> LanguageDetector<'a> {
    fn new(model: LanguageModel, models: &'a Models) -> Result<Self, String> {
        let available = models.langs();
        let candidates = choose_candidates(&available)?;
        Ok(Self { model, candidates })
    }

    fn detect(&self, audio: &[f32]) -> Option<(&'a str, f32)> {
        let (detected, confidence) = self.model.detect(audio, &self.candidates)?;
        self.candidates
            .iter()
            .copied()
            .find(|candidate| *candidate == detected.as_str())
            .map(|language| (language, confidence))
    }
}

fn choose_candidates<'a>(available: &[&'a str]) -> Result<Vec<&'a str>, String> {
    let mut candidates = Vec::with_capacity(SUPPORTED_LANGUAGES.len());
    let mut missing = Vec::new();
    for language in SUPPORTED_LANGUAGES {
        if let Some(found) = available.iter().copied().find(|item| *item == language) {
            candidates.push(found);
        } else {
            missing.push(language);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "в модели распознавания нет нужных языков: {}",
            missing.join(", ")
        ));
    }
    Ok(candidates)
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
    let detector = match load_detector(&paths, &models, threads) {
        Ok(detector) => detector,
        Err(error) => {
            *lock(&shared.worker_tx) = None;
            set_status(&shared, Phase::Error, Some(error), false);
            return;
        }
    };
    let mut translation_engine = paths
        .translation
        .clone()
        .map(|translation_paths| TranslationEngine::new(translation_paths, threads));
    set_status(&shared, Phase::Idle, None, false);

    loop {
        match receiver.recv() {
            Ok(WorkerCmd::Start {
                microphone,
                silence_timeout_secs,
                translation,
            }) => record_session(
                &shared,
                &models,
                &detector,
                &receiver,
                RecordingSetup {
                    microphone: microphone.as_deref(),
                    silence_timeout_secs,
                    translation: translation.as_ref(),
                    translation_engine: &mut translation_engine,
                },
            ),
            Ok(WorkerCmd::Stop) => {}
            Err(_) => break,
        }
    }

    *lock(&shared.worker_tx) = None;
}

fn load_detector<'a>(
    paths: &ModelPaths,
    models: &'a Models,
    threads: usize,
) -> Result<LanguageDetector<'a>, String> {
    let lid_bytes = fs::read(&paths.lid).map_err(|error| {
        format!(
            "не удалось прочитать модель определения языка {}: {error}",
            paths.lid.display()
        )
    })?;
    let vad_bytes = fs::read(&paths.vad)
        .map_err(|error| format!("не удалось прочитать модель VAD: {error}"))?;
    let mut model = LanguageModel::from_bytes(&lid_bytes)
        .map_err(|error| format!("не удалось загрузить модель определения языка: {error}"))?;
    model
        .set_vad(&vad_bytes)
        .map_err(|error| format!("не удалось подготовить VAD для определения языка: {error}"))?;
    model.set_threads(threads);
    LanguageDetector::new(model, models)
}

fn open_session<'a>(
    models: &'a Models,
    language: &str,
    buffered: &[f32],
) -> Result<(Session<'a>, Vec<Event>), String> {
    let mut session = Session::new(models, language, tinyasr::Options::default())
        .map_err(|error| format!("не удалось начать распознавание ({language}): {error}"))?;
    let events = session.push(buffered);
    Ok((session, events))
}

/// One running ASR session plus everything needed to revise its output.
struct LiveSession<'a> {
    session: Session<'a>,
    transcript: Transcript,
    last_full: String,
    last_activity: Instant,
    typist: Option<Typist>,
    live_typing: bool,
}

impl<'a> LiveSession<'a> {
    fn new(session: Session<'a>, typist: Option<Typist>) -> Self {
        let live_typing = typist.is_some();
        Self {
            session,
            transcript: Transcript::default(),
            last_full: String::new(),
            last_activity: Instant::now(),
            typist,
            live_typing,
        }
    }

    fn apply_events(&mut self, shared: &AppShared, events: Vec<Event>) {
        if events.is_empty() {
            return;
        }
        for event in events {
            self.transcript.apply(event);
        }

        let rendered = self.transcript.render();
        let full = rendered.full();
        if full == self.last_full {
            return;
        }
        self.last_full = full.clone();
        self.last_activity = Instant::now();

        emit_text(
            shared,
            TextUpdate {
                committed: rendered.committed,
                partial: rendered.partial,
            },
        );

        let lost = match self.typist.as_mut() {
            Some(current) => current.sync(&full) == SyncOutcome::Lost,
            None => false,
        };
        if lost {
            self.typist = None;
            self.mark_typing_lost(shared);
        }
    }

    fn mark_typing_lost(&mut self, shared: &AppShared) {
        if self.live_typing {
            self.live_typing = false;
            if lock(&shared.status).phase == Phase::Recording {
                set_status(shared, Phase::Recording, None, false);
            }
        }
    }

    /// Drops text that was produced under the provisional language, both in the
    /// overlay and in the focused input field. The final text is typed again by
    /// the next language's session events.
    fn reset_output(&mut self, shared: &AppShared) {
        self.transcript = Transcript::default();
        self.last_full.clear();
        emit_text(shared, TextUpdate::default());

        let lost = match self.typist.as_mut() {
            Some(current) => current.sync("") == SyncOutcome::Lost,
            None => false,
        };
        if lost {
            self.typist = None;
            self.mark_typing_lost(shared);
        }
    }

    fn switch_language(
        &mut self,
        shared: &AppShared,
        models: &'a Models,
        language: &str,
        prefix: &[f32],
    ) -> Result<(), String> {
        let (new_session, events) = open_session(models, language, prefix)?;
        self.reset_output(shared);
        self.session = new_session;
        self.last_activity = Instant::now();
        self.apply_events(shared, events);
        Ok(())
    }
}

struct RecordingSetup<'a> {
    microphone: Option<&'a str>,
    silence_timeout_secs: u64,
    translation: Option<&'a TranslationConfig>,
    translation_engine: &'a mut Option<TranslationEngine>,
}

fn record_session(
    shared: &AppShared,
    models: &Models,
    detector: &LanguageDetector<'_>,
    receiver: &Receiver<WorkerCmd>,
    setup: RecordingSetup<'_>,
) {
    let RecordingSetup {
        microphone,
        silence_timeout_secs,
        translation: translation_config,
        translation_engine,
    } = setup;
    let (audio_tx, audio_rx) = mpsc::channel::<Vec<f32>>();
    let capture = match audio::start_capture(audio_tx, microphone) {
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

    // Start streaming immediately with Russian, as the DSH plugin does with its
    // configured language. English switches the session once tinylid is sure.
    let (session, initial_events) = match open_session(models, INITIAL_LANGUAGE, &[]) {
        Ok(created) => created,
        Err(error) => {
            drop(capture);
            fail(shared, error);
            return;
        }
    };
    let mut live = LiveSession::new(session, Typist::start());
    set_status(shared, Phase::Recording, None, live.live_typing);
    live.apply_events(shared, initial_events);

    let timeout = Duration::from_secs(silence_timeout_secs.clamp(5, 10));
    let mut next_lid_check = LID_FIRST_SAMPLES;
    let mut lid_buffer = Vec::<f32>::new();
    let mut lid_done = false;
    let mut translation_audio = Vec::<f32>::new();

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
                    if translation_config.is_some() {
                        translation_audio.extend_from_slice(&resampled);
                    }
                    if !lid_done {
                        lid_buffer.extend_from_slice(&resampled);
                    }
                    let events = live.session.push(&resampled);
                    live.apply_events(shared, events);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        if !lid_done && lid_buffer.len() >= next_lid_check {
            next_lid_check = next_lid_check.saturating_add(LID_RETRY_SAMPLES);
            if let Some((language, confidence)) = detector.detect(&lid_buffer) {
                if language == ENGLISH_LANGUAGE && confidence >= LID_ENGLISH_CONFIDENCE {
                    if let Err(error) =
                        live.switch_language(shared, models, ENGLISH_LANGUAGE, &lid_buffer)
                    {
                        fail(shared, error);
                        return;
                    }
                    lid_done = true;
                    lid_buffer.clear();
                } else if language == INITIAL_LANGUAGE && confidence >= LID_RUSSIAN_CONFIDENCE {
                    lid_done = true;
                    lid_buffer.clear();
                }
            }
            if !lid_done && lid_buffer.len() >= LID_MAX_SAMPLES {
                lid_done = true;
                lid_buffer.clear();
            }
        }

        match receiver.recv_timeout(WORKER_POLL) {
            Ok(WorkerCmd::Stop) => break 'recording,
            Ok(WorkerCmd::Start { .. }) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break 'recording,
        }

        if live.last_activity.elapsed() >= timeout {
            break 'recording;
        }
    }

    drop(capture);
    set_status(shared, Phase::Finishing, None, false);

    let tail = resampler.flush();
    if !tail.is_empty() {
        if translation_config.is_some() {
            translation_audio.extend_from_slice(&tail);
        }
        if !lid_done {
            lid_buffer.extend_from_slice(&tail);
        }
        let events = live.session.push(&tail);
        live.apply_events(shared, events);
    }

    // A short English phrase may end before tinylid reaches its switch threshold.
    // Check the complete buffered phrase once and retry in English before finishing.
    if !lid_done {
        let switch_to_english =
            detector
                .detect(&lid_buffer)
                .is_some_and(|(language, confidence)| {
                    language == ENGLISH_LANGUAGE && confidence >= LID_ENGLISH_CONFIDENCE
                });
        if switch_to_english
            && let Err(error) = live.switch_language(shared, models, ENGLISH_LANGUAGE, &lid_buffer)
        {
            fail(shared, error);
            return;
        }
        lid_buffer.clear();
    }

    let finish_events = live.session.finish();
    live.apply_events(shared, finish_events);
    live.transcript.finish();

    let mut final_text = live.transcript.render().full();
    emit_text(
        shared,
        TextUpdate {
            committed: final_text.clone(),
            partial: String::new(),
        },
    );
    if let Some(typist) = live.typist.as_mut() {
        let _ = typist.sync(&final_text);
    }

    let mut translated_output = false;
    let mut translation_error = None;
    if let Some(config) = translation_config
        && !translation_audio.is_empty()
    {
        let result = translation::translate_recording(
            models,
            translation_engine.as_mut(),
            config,
            &translation_audio,
            || {
                emit_text(
                    shared,
                    TextUpdate {
                        committed: "Перевожу…".to_owned(),
                        partial: String::new(),
                    },
                );
            },
        );
        match result {
            Ok(TranslationOutcome::NotTriggered) => {}
            Ok(TranslationOutcome::Translated(translated)) => {
                final_text = translated;
                translated_output = true;
                emit_text(
                    shared,
                    TextUpdate {
                        committed: final_text.clone(),
                        partial: String::new(),
                    },
                );
                if let Some(typist) = live.typist.as_mut() {
                    let _ = typist.sync(&final_text);
                }
            }
            Ok(TranslationOutcome::Empty) => {
                final_text.clear();
                emit_text(shared, TextUpdate::default());
                if let Some(typist) = live.typist.as_mut() {
                    let _ = typist.sync("");
                }
            }
            Err(error) => {
                translation_error = Some(format!("Не удалось перевести текст: {error}"));
            }
        }
    }
    drop(translation_audio);

    let outcome = if final_text.is_empty() {
        Ok("Речь не распознана".to_owned())
    } else {
        inject::copy_to_clipboard(&final_text).map(|()| {
            if translated_output {
                "Перевод скопирован в буфер обмена".to_owned()
            } else {
                "Текст скопирован в буфер обмена".to_owned()
            }
        })
    };

    if let Err(error) = overlay::hide_overlay(&shared.app) {
        eprintln!("overlay: {error}");
    }
    match (translation_error, outcome) {
        (Some(error), _) => set_status(shared, Phase::Error, Some(error), false),
        (None, Ok(message)) => set_status(shared, Phase::Idle, Some(message), false),
        (None, Err(error)) => set_status(shared, Phase::Error, Some(error), false),
    }
}

fn fail(shared: &AppShared, message: String) {
    if let Err(error) = overlay::hide_overlay(&shared.app) {
        eprintln!("overlay: {error}");
    }
    set_status(shared, Phase::Error, Some(message), false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_only_russian_and_english() {
        let available = ["uk", "en", "ru", "de"];
        let candidates = choose_candidates(&available).expect("both required languages exist");
        assert_eq!(candidates, ["ru", "en"]);
        assert!(!candidates.contains(&"uk"));
    }

    #[test]
    fn candidates_require_both_supported_languages() {
        let available = ["ru", "uk"];
        assert!(choose_candidates(&available).is_err());
    }
}
