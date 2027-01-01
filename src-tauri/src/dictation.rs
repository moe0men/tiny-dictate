//! The recognition worker: microphone audio in, live text and clipboard out.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tinyasr::lid::Model as LanguageModel;
use tinyasr::{Event, Models, Session};

use crate::audio::{self, StreamResampler};
use crate::custom_commands::{
    self, CommandMatcher, CommandState as CustomCommandState, CustomCommand,
};
use crate::inject::{self, SyncOutcome, Typist};
use crate::overlay;
use crate::sound::{self, SoundSlot};
use crate::state::{AppShared, Phase, TextUpdate, TranslationUpdate, emit_text, lock, set_status};
use crate::text::{Fragment, Transcript};
use crate::translation::{
    self, LiveTranslationHandle, Target, TranslationEngine, TranslationOutcome, TranslationPaths,
    TriggerHit,
};

const MAX_THREADS: usize = 4;
const WORKER_POLL: Duration = Duration::from_millis(12);
const LIVE_TRANSLATION_INTERVAL: Duration = Duration::from_millis(250);
const FINAL_TRANSLATION_TIMEOUT: Duration = Duration::from_secs(120);
const SAMPLE_RATE: usize = 16_000;
const LID_FIRST_SAMPLES: usize = 16_000;
const LID_RETRY_SAMPLES: usize = 8_000;
const LID_ENGLISH_CONFIDENCE: f32 = 0.35;
const LID_RUSSIAN_CONFIDENCE: f32 = 0.5;
const LID_MAX_SAMPLES: usize = 20 * 16_000;
const INITIAL_LANGUAGE: &str = "ru";
const ENGLISH_LANGUAGE: &str = "en";
const SUPPORTED_LANGUAGES: [&str; 2] = ["ru", "en"];
static SHARED_MODELS: OnceLock<Result<Arc<Models>, String>> = OnceLock::new();

#[derive(Debug)]
pub enum WorkerCmd {
    Start {
        microphone: Option<String>,
        silence_timeout_secs: u64,
        translation_enabled: bool,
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

fn worker_threads() -> usize {
    thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .clamp(1, MAX_THREADS)
}

/// Loads the recognition models once for both dictation and voice activation.
///
/// # Errors
///
/// Returns a message when either model file cannot be loaded.
pub fn load_shared_models(paths: &ModelPaths) -> Result<Arc<Models>, String> {
    SHARED_MODELS
        .get_or_init(|| {
            let mut models = Models::load_file(&paths.asr, &paths.vad)
                .map_err(|error| format!("не удалось загрузить модель распознавания: {error}"))?;
            models.set_threads(worker_threads());
            Ok(Arc::new(models))
        })
        .clone()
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
    let models = match load_shared_models(&paths) {
        Ok(models) => models,
        Err(error) => {
            *lock(&shared.worker_tx) = None;
            set_status(&shared, Phase::Error, Some(error), false);
            return;
        }
    };
    let threads = worker_threads();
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
    let mut live_translator = match paths.translation.clone() {
        Some(translation_paths) => {
            match translation::spawn_live_translator(translation_paths, threads) {
                Ok(handle) => Some(handle),
                Err(error) => {
                    eprintln!("translation: {error}");
                    None
                }
            }
        }
        None => None,
    };
    set_status(&shared, Phase::Idle, None, false);

    loop {
        match receiver.recv() {
            Ok(WorkerCmd::Start {
                microphone,
                silence_timeout_secs,
                translation_enabled,
            }) => record_session(
                &shared,
                &models,
                &detector,
                &receiver,
                RecordingSetup {
                    microphone: microphone.as_deref(),
                    silence_timeout_secs,
                    translation_enabled,
                    translation_engine: &mut translation_engine,
                    live_translator: &mut live_translator,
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
    translation_mode: Option<Target>,
    custom_commands: Vec<CustomCommand>,
    command_matcher: CommandMatcher,
}

enum LiveOutcome {
    Unchanged,
    /// The transcript is only the beginning of a custom command phrase.
    PendingCommand,
    /// Full source text while translation mode is active.
    Source(String),
    /// The transcript starts with an enabled custom command phrase.
    CustomCommand(CustomCommand),
}

impl<'a> LiveSession<'a> {
    fn new(
        session: Session<'a>,
        typist: Option<Typist>,
        custom_commands: Vec<CustomCommand>,
    ) -> Self {
        let live_typing = typist.is_some();
        let command_matcher = CommandMatcher::new(&custom_commands);
        Self {
            session,
            transcript: Transcript::default(),
            last_full: String::new(),
            last_activity: Instant::now(),
            typist,
            live_typing,
            translation_mode: None,
            custom_commands,
            command_matcher,
        }
    }

    /// Applies ASR events. In translation mode it returns the full source text;
    /// in normal mode it emits and types the text unless the transcript may
    /// still be the beginning of a custom command.
    fn apply_events(&mut self, shared: &AppShared, events: Vec<Event>) -> LiveOutcome {
        if events.is_empty() {
            return LiveOutcome::Unchanged;
        }
        for event in events {
            self.transcript.apply(event);
        }

        let rendered = self.transcript.render();
        let full = rendered.full();
        if full == self.last_full {
            return LiveOutcome::Unchanged;
        }
        self.last_full = full.clone();
        self.last_activity = Instant::now();

        if self.translation_mode.is_some() {
            return LiveOutcome::Source(full);
        }

        match self.command_matcher.detect(self.transcript.fragments()) {
            CustomCommandState::Matched(index) => match self.custom_commands.get(index).cloned() {
                Some(command) => {
                    self.reset_output(shared);
                    LiveOutcome::CustomCommand(command)
                }
                None => LiveOutcome::Unchanged,
            },
            CustomCommandState::Prefix => LiveOutcome::PendingCommand,
            CustomCommandState::None => {
                emit_text(
                    shared,
                    TextUpdate {
                        committed: rendered.committed,
                        partial: rendered.partial,
                        translation: None,
                    },
                );
                self.sync_output(shared, &full);
                LiveOutcome::Unchanged
            }
        }
    }

    fn sync_output(&mut self, shared: &AppShared, text: &str) {
        let lost = match self.typist.as_mut() {
            Some(current) => current.sync(text) == SyncOutcome::Lost,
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
        self.sync_output(shared, "");
    }

    fn switch_language(
        &mut self,
        shared: &AppShared,
        models: &'a Models,
        language: &str,
        prefix: &[f32],
    ) -> Result<LiveOutcome, String> {
        let (new_session, events) = open_session(models, language, prefix)?;
        self.reset_output(shared);
        self.session = new_session;
        self.last_activity = Instant::now();
        Ok(self.apply_events(shared, events))
    }
}

struct LiveTranslation {
    target: Target,
    source: String,
    translated: String,
    revision: u64,
    last_requested_source: String,
    last_request_time: Option<Instant>,
    last_emitted: Option<(String, String)>,
    error: Option<String>,
    done: bool,
}

impl LiveTranslation {
    fn new(target: Target) -> Self {
        Self {
            target,
            source: String::new(),
            translated: String::new(),
            revision: 0,
            last_requested_source: String::new(),
            last_request_time: None,
            last_emitted: None,
            error: None,
            done: false,
        }
    }
}

fn emit_translation(shared: &AppShared, state: &mut LiveTranslation) {
    let key = (state.source.clone(), state.translated.clone());
    if state.last_emitted.as_ref() == Some(&key) {
        return;
    }
    emit_text(
        shared,
        TextUpdate {
            committed: String::new(),
            partial: String::new(),
            translation: Some(TranslationUpdate {
                source: state.source.clone(),
                translated: state.translated.clone(),
            }),
        },
    );
    state.last_emitted = Some(key);
}

fn request_live_translation(
    handle: &mut Option<LiveTranslationHandle>,
    state: &mut LiveTranslation,
    force: bool,
    final_pass: bool,
) -> bool {
    if state.source.trim().is_empty() {
        return false;
    }
    if !force && state.source == state.last_requested_source {
        return false;
    }
    if !force
        && state
            .last_request_time
            .is_some_and(|time| time.elapsed() < LIVE_TRANSLATION_INTERVAL)
    {
        return false;
    }
    let Some(handle) = handle.as_mut() else {
        return false;
    };
    state.revision = handle.request(state.target, &state.source, final_pass);
    state.last_requested_source = state.source.clone();
    state.last_request_time = Some(Instant::now());
    state.done = false;
    true
}

fn apply_live_result(
    shared: &AppShared,
    state: &mut LiveTranslation,
    result: translation::LiveResult,
) -> bool {
    if result.revision != state.revision {
        return false;
    }
    if let Some(error) = result.error {
        if state.error.is_none() {
            state.error = Some(error);
        }
        state.done = result.done;
        return false;
    }
    let translated = result.text.trim().to_owned();
    let changed = translated != state.translated;
    state.translated = translated;
    if result.done {
        state.done = true;
    }
    if changed {
        emit_translation(shared, state);
    }
    changed
}

fn poll_live_results(
    shared: &AppShared,
    live: &mut LiveSession<'_>,
    state: &mut LiveTranslation,
    handle: &Option<LiveTranslationHandle>,
) {
    let mut changed = false;
    while let Some(result) = handle.as_ref().and_then(LiveTranslationHandle::try_recv) {
        changed |= apply_live_result(shared, state, result);
    }
    if changed {
        live.sync_output(shared, &state.translated);
    }
}

fn wait_for_final_translation(
    shared: &AppShared,
    state: &mut LiveTranslation,
    handle: &Option<LiveTranslationHandle>,
) {
    let deadline = Instant::now() + FINAL_TRANSLATION_TIMEOUT;
    while !state.done && state.error.is_none() {
        if Instant::now() >= deadline {
            state.error = Some("перевод не завершился вовремя".to_owned());
            break;
        }
        let Some(handle) = handle.as_ref() else {
            state.error = Some("поток перевода недоступен".to_owned());
            break;
        };
        match handle.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => {
                let _ = apply_live_result(shared, state, result);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                state.error = Some("поток перевода недоступен".to_owned());
                break;
            }
        }
    }
}

fn activate_live_translation<'a>(
    shared: &AppShared,
    models: &'a Models,
    live: &mut LiveSession<'a>,
    translation_audio: &[f32],
    hit: TriggerHit,
) -> Result<LiveTranslation, String> {
    let source_language = hit.target.source();
    let start = ((hit.content_start.max(0.0) * SAMPLE_RATE as f32).round() as usize)
        .min(translation_audio.len());
    let prefix = &translation_audio[start..];
    let (new_session, events) = open_session(models, source_language, prefix)?;

    live.reset_output(shared);
    live.session = new_session;
    live.translation_mode = Some(hit.target);
    live.last_activity = Instant::now();

    let mut state = LiveTranslation::new(hit.target);
    let overlay_settings = lock(&shared.settings).clone();
    if let Err(error) = overlay::set_translation_layout(&shared.app, &overlay_settings, true) {
        eprintln!("overlay: {error}");
    }
    emit_translation(shared, &mut state);
    if let LiveOutcome::Source(source) = live.apply_events(shared, events) {
        state.source = source;
        emit_translation(shared, &mut state);
    }
    Ok(state)
}

struct RecordingSetup<'a> {
    microphone: Option<&'a str>,
    silence_timeout_secs: u64,
    translation_enabled: bool,
    translation_engine: &'a mut Option<TranslationEngine>,
    live_translator: &'a mut Option<LiveTranslationHandle>,
}

fn finish_custom_command(shared: &AppShared, live: &mut LiveSession<'_>, command: &CustomCommand) {
    live.reset_output(shared);
    if let Err(error) = overlay::hide_overlay(&shared.app) {
        eprintln!("overlay: {error}");
    }
    let (action, second) = {
        let toggles = lock(&shared.command_toggles);
        let (action, second) = toggles.next_action(command);
        (action.to_owned(), second)
    };
    match custom_commands::run_action(&action, command.mode) {
        Ok(()) => {
            lock(&shared.command_toggles).record(command, second);
            set_status(
                shared,
                Phase::Idle,
                Some(format!("Команда «{}» запущена", command.title)),
                false,
            );
            sound::play_event(shared, SoundSlot::Done);
        }
        Err(error) => set_status(
            shared,
            Phase::Error,
            Some(format!(
                "Не удалось выполнить команду «{}»: {error}",
                command.title
            )),
            false,
        ),
    }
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
        translation_enabled,
        translation_engine,
        live_translator,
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

    // Start streaming immediately with Russian. English switches the session
    // once tinylid is sure; a translation command switches it explicitly.
    let (session, initial_events) = match open_session(models, INITIAL_LANGUAGE, &[]) {
        Ok(created) => created,
        Err(error) => {
            drop(capture);
            fail(shared, error);
            return;
        }
    };
    let enabled_commands = custom_commands::enabled(&lock(&shared.custom_commands));
    let mut live = LiveSession::new(session, Typist::start(), enabled_commands);
    set_status(shared, Phase::Recording, None, live.live_typing);
    sound::play_event(shared, SoundSlot::Listen);
    let _ = live.apply_events(shared, initial_events);

    let timeout = Duration::from_secs(silence_timeout_secs.clamp(1, 10));
    let mut next_lid_check = LID_FIRST_SAMPLES;
    let mut lid_buffer = Vec::<f32>::new();
    let mut lid_done = false;
    let mut translation_audio = Vec::<f32>::new();
    let mut live_translation: Option<LiveTranslation> = None;
    let mut triggered_command: Option<CustomCommand> = None;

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
                    if translation_enabled {
                        translation_audio.extend_from_slice(&resampled);
                    }
                    if !lid_done {
                        lid_buffer.extend_from_slice(&resampled);
                    }
                    let events = live.session.push(&resampled);
                    let had_events = !events.is_empty();
                    let mut pending_command = false;
                    match live.apply_events(shared, events) {
                        LiveOutcome::Source(source) => {
                            if let Some(state) = live_translation.as_mut() {
                                state.source = source;
                                emit_translation(shared, state);
                            }
                        }
                        LiveOutcome::CustomCommand(command) => {
                            triggered_command = Some(command);
                            break 'recording;
                        }
                        LiveOutcome::PendingCommand => {
                            pending_command = true;
                        }
                        LiveOutcome::Unchanged => {}
                    }

                    if had_events
                        && translation_enabled
                        && live_translation.is_none()
                        && !pending_command
                    {
                        let fragments: Vec<Fragment> =
                            live.transcript.fragments().cloned().collect();
                        let hit = translation::detect_live_trigger(&fragments);
                        if let Some(hit) = hit {
                            match activate_live_translation(
                                shared,
                                models,
                                &mut live,
                                &translation_audio,
                                hit,
                            ) {
                                Ok(state) => {
                                    live_translation = Some(state);
                                    lid_done = true;
                                    lid_buffer.clear();
                                    if let Some(state) = live_translation.as_mut() {
                                        let _ = request_live_translation(
                                            live_translator,
                                            state,
                                            true,
                                            false,
                                        );
                                    }
                                }
                                Err(error) => {
                                    fail(shared, error);
                                    return;
                                }
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        if !lid_done && lid_buffer.len() >= next_lid_check {
            next_lid_check = next_lid_check.saturating_add(LID_RETRY_SAMPLES);
            if let Some((language, confidence)) = detector.detect(&lid_buffer) {
                if language == ENGLISH_LANGUAGE && confidence >= LID_ENGLISH_CONFIDENCE {
                    match live.switch_language(shared, models, ENGLISH_LANGUAGE, &lid_buffer) {
                        Ok(LiveOutcome::CustomCommand(command)) => {
                            triggered_command = Some(command);
                            break 'recording;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            fail(shared, error);
                            return;
                        }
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

        if let Some(state) = live_translation.as_mut() {
            poll_live_results(shared, &mut live, state, live_translator);
            let _ = request_live_translation(live_translator, state, false, false);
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
    if let Some(command) = triggered_command.take() {
        // A custom command owns the feedback: only its `done` sound plays, the
        // regular recording-stop sound is skipped.
        finish_custom_command(shared, &mut live, &command);
        return;
    }
    set_status(shared, Phase::Finishing, None, false);

    let tail = resampler.flush();
    if !tail.is_empty() {
        if translation_enabled {
            translation_audio.extend_from_slice(&tail);
        }
        if !lid_done {
            lid_buffer.extend_from_slice(&tail);
        }
        let events = live.session.push(&tail);
        match live.apply_events(shared, events) {
            LiveOutcome::Source(source) => {
                if let Some(state) = live_translation.as_mut() {
                    state.source = source;
                    emit_translation(shared, state);
                }
            }
            LiveOutcome::CustomCommand(command) => {
                finish_custom_command(shared, &mut live, &command);
                return;
            }
            LiveOutcome::PendingCommand | LiveOutcome::Unchanged => {}
        }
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
        if switch_to_english {
            match live.switch_language(shared, models, ENGLISH_LANGUAGE, &lid_buffer) {
                Ok(LiveOutcome::CustomCommand(command)) => {
                    finish_custom_command(shared, &mut live, &command);
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    fail(shared, error);
                    return;
                }
            }
        }
        lid_buffer.clear();
    }

    let finish_events = live.session.finish();
    match live.apply_events(shared, finish_events) {
        LiveOutcome::Source(source) => {
            if let Some(state) = live_translation.as_mut() {
                state.source = source;
                emit_translation(shared, state);
            }
        }
        LiveOutcome::CustomCommand(command) => {
            finish_custom_command(shared, &mut live, &command);
            return;
        }
        LiveOutcome::PendingCommand | LiveOutcome::Unchanged => {}
    }
    live.transcript.finish();
    if let CustomCommandState::Matched(index) =
        live.command_matcher.detect(live.transcript.fragments())
        && let Some(command) = live.custom_commands.get(index).cloned()
    {
        finish_custom_command(shared, &mut live, &command);
        return;
    }

    // The stop sound is deferred until every final command check has run, so
    // a command recognized in the tail or final ASR pass does not produce the
    // stop sound before its `done` sound.
    sound::play_event(shared, SoundSlot::Stop);

    let mut translated_output = false;
    let mut translation_error = None;

    let final_text = if let Some(state) = live_translation.as_mut() {
        let source = live.transcript.render().full();
        state.source = source.clone();
        emit_translation(shared, state);
        if source.trim().is_empty() {
            String::new()
        } else if let Some(error) = state.error.clone() {
            translation_error = Some(format!("Не удалось перевести текст: {error}"));
            live.sync_output(shared, &source);
            source
        } else if request_live_translation(live_translator, state, true, true) {
            wait_for_final_translation(shared, state, live_translator);
            if let Some(error) = state.error.clone() {
                translation_error = Some(format!("Не удалось перевести текст: {error}"));
                live.sync_output(shared, &source);
                source
            } else {
                translated_output = true;
                let translated = state.translated.clone();
                live.sync_output(shared, &translated);
                translated
            }
        } else {
            translation_error = Some(
                "Не удалось перевести текст: модели перевода не найдены. Выполните npm run fetch-models перед сборкой."
                    .to_owned(),
            );
            live.sync_output(shared, &source);
            source
        }
    } else {
        let mut final_text = live.transcript.render().full();
        emit_text(
            shared,
            TextUpdate {
                committed: final_text.clone(),
                partial: String::new(),
                translation: None,
            },
        );
        live.sync_output(shared, &final_text);

        if translation_enabled && !translation_audio.is_empty() {
            let result = translation::translate_recording(
                models,
                translation_engine.as_mut(),
                &translation_audio,
                || {
                    emit_text(
                        shared,
                        TextUpdate {
                            committed: "Перевожу…".to_owned(),
                            partial: String::new(),
                            translation: None,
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
                            translation: None,
                        },
                    );
                    live.sync_output(shared, &final_text);
                }
                Ok(TranslationOutcome::Empty) => {
                    final_text.clear();
                    emit_text(shared, TextUpdate::default());
                    live.sync_output(shared, "");
                }
                Err(error) => {
                    translation_error = Some(format!("Не удалось перевести текст: {error}"));
                }
            }
        }
        final_text
    };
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
