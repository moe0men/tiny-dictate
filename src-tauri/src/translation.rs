//! Offline command-triggered translation between Russian and English.
//!
//! Trigger phrases are built in. A live worker streams a greedy translation of
//! the current transcript while speech recognition continues, and a final
//! higher-quality pass produces the text that is inserted and copied.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use tinyasr::{Models, Transcription};
use tinytranslate::{SharedCore, TranslateOptions, Translator};

use crate::text::Fragment;

const SAMPLE_RATE: usize = 16_000;
const COMMAND_PROBE_SECS: usize = 10;
const CONTENT_START_TOLERANCE_SECS: f32 = 0.08;

/// Built-in phrases that switch live dictation into translation mode.
pub const TO_ENGLISH_PHRASES: &[&str] = &[
    "перевести на английский",
    "переведи на английский",
    "перевести на английском",
    "переведи на английском",
    "перевести на англ",
    "переведи на англ",
    "перевести текст на английский",
    "переведи текст на английский",
    "translate to english",
    "translate into english",
];

/// Built-in phrases that switch live dictation into translation mode.
pub const TO_RUSSIAN_PHRASES: &[&str] = &[
    "перевести на русский",
    "переведи на русский",
    "перевести на русском",
    "переведи на русском",
    "перевести на рус",
    "переведи на рус",
    "перевести текст на русский",
    "переведи текст на русский",
    "translate to russian",
    "translate into russian",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    English,
    Russian,
}

impl Target {
    #[must_use]
    pub const fn language(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Russian => "ru",
        }
    }

    /// Translation is defined only for the opposite supported source language.
    #[must_use]
    pub const fn source(self) -> &'static str {
        match self {
            Self::English => "ru",
            Self::Russian => "en",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TranslationPaths {
    pub core: PathBuf,
    pub ru: PathBuf,
    pub ru_in: PathBuf,
    pub ru_out: PathBuf,
    pub en: PathBuf,
    pub en_in: PathBuf,
    pub en_out: PathBuf,
}

impl TranslationPaths {
    #[must_use]
    pub fn from_dir(dir: &Path) -> Self {
        Self {
            core: dir.join("core.ttpack"),
            ru: dir.join("ru.ttpack"),
            ru_in: dir.join("ru_in.ttpack"),
            ru_out: dir.join("ru_out.ttpack"),
            en: dir.join("en.ttpack"),
            en_in: dir.join("en_in.ttpack"),
            en_out: dir.join("en_out.ttpack"),
        }
    }

    #[must_use]
    pub fn all_exist(&self) -> bool {
        [
            &self.core,
            &self.ru,
            &self.ru_in,
            &self.ru_out,
            &self.en,
            &self.en_in,
            &self.en_out,
        ]
        .iter()
        .all(|path| path.is_file())
    }
}

/// Lazily loaded tinytranslate packs. Each worker owns this struct and reuses
/// loaded directions for later recordings.
pub struct TranslationEngine {
    paths: TranslationPaths,
    core: Option<Arc<SharedCore>>,
    ru_to_en: Option<Translator>,
    en_to_ru: Option<Translator>,
    threads: usize,
}

impl TranslationEngine {
    #[must_use]
    pub fn new(paths: TranslationPaths, threads: usize) -> Self {
        Self {
            paths,
            core: None,
            ru_to_en: None,
            en_to_ru: None,
            threads: threads.clamp(1, 16),
        }
    }

    fn core(&mut self) -> Result<Arc<SharedCore>, String> {
        if let Some(core) = &self.core {
            return Ok(Arc::clone(core));
        }
        let core = SharedCore::from_file(&self.paths.core).map_err(|error| {
            format!(
                "не удалось загрузить ядро модели перевода {}: {error}",
                self.paths.core.display()
            )
        })?;
        let core = Arc::new(core);
        self.core = Some(Arc::clone(&core));
        Ok(core)
    }

    fn ensure_translator(&mut self, target: Target) -> Result<(), String> {
        let already_loaded = match target {
            Target::English => self.ru_to_en.is_some(),
            Target::Russian => self.en_to_ru.is_some(),
        };
        if already_loaded {
            return Ok(());
        }

        let core = self.core()?;
        let translator = match target {
            Target::English => Translator::load_with_core(
                core,
                &self.paths.ru,
                &self.paths.ru_in,
                &self.paths.en,
                &self.paths.en_out,
            ),
            Target::Russian => Translator::load_with_core(
                core,
                &self.paths.en,
                &self.paths.en_in,
                &self.paths.ru,
                &self.paths.ru_out,
            ),
        }
        .map_err(|error| {
            format!(
                "не удалось загрузить модель перевода ({} → {}): {error}",
                target.source(),
                target.language()
            )
        })?;
        let mut translator = translator;
        translator.set_threads(self.threads);
        match target {
            Target::English => self.ru_to_en = Some(translator),
            Target::Russian => self.en_to_ru = Some(translator),
        }
        Ok(())
    }

    fn translator(&mut self, target: Target) -> Result<&Translator, String> {
        self.ensure_translator(target)?;
        match target {
            Target::English => self.ru_to_en.as_ref(),
            Target::Russian => self.en_to_ru.as_ref(),
        }
        .ok_or_else(|| "модель перевода не загружена".to_owned())
    }

    fn translate(&mut self, target: Target, text: &str) -> Result<String, String> {
        let translator = self.translator(target)?;
        let options = TranslateOptions {
            beam: tinytranslate::DEFAULT_BEAM,
            ..TranslateOptions::default()
        };
        let translated = translator.translate_with_options(text, options);
        let translated = translated.trim().to_owned();
        if translated.is_empty() {
            return Err("модель перевода вернула пустой текст".to_owned());
        }
        Ok(translated)
    }
}

#[derive(Debug)]
struct LiveRequest {
    revision: u64,
    target: Target,
    text: String,
    final_pass: bool,
}

/// One progressive or final translation result from the live worker.
#[derive(Debug)]
pub struct LiveResult {
    pub revision: u64,
    pub text: String,
    pub done: bool,
    pub error: Option<String>,
}

/// Handle used by the dictation worker. Requests are coalesced by the
/// translation thread, so a slow translation never delays audio capture.
pub struct LiveTranslationHandle {
    requests: Sender<LiveRequest>,
    results: Receiver<LiveResult>,
    next_revision: u64,
}

impl LiveTranslationHandle {
    /// Queues a translation and returns its revision. `final_pass` selects
    /// higher-quality non-streaming decoding.
    pub fn request(&mut self, target: Target, text: &str, final_pass: bool) -> u64 {
        self.next_revision = self.next_revision.saturating_add(1);
        let revision = self.next_revision;
        let _ = self.requests.send(LiveRequest {
            revision,
            target,
            text: text.to_owned(),
            final_pass,
        });
        revision
    }

    #[must_use]
    pub fn try_recv(&self) -> Option<LiveResult> {
        self.results.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<LiveResult, RecvTimeoutError> {
        self.results.recv_timeout(timeout)
    }
}

/// Starts the live translation thread. It loads models lazily on the first
/// request and stays alive for the whole process lifetime.
pub fn spawn_live_translator(
    paths: TranslationPaths,
    threads: usize,
) -> Result<LiveTranslationHandle, String> {
    let (request_tx, request_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    thread::Builder::new()
        .name("tiny-dictate-translate".to_owned())
        .spawn(move || live_worker(paths, threads, request_rx, result_tx))
        .map_err(|error| format!("не удалось запустить поток перевода: {error}"))?;
    Ok(LiveTranslationHandle {
        requests: request_tx,
        results: result_rx,
        next_revision: 0,
    })
}

fn send_result(
    results: &Sender<LiveResult>,
    revision: u64,
    text: String,
    done: bool,
    error: Option<String>,
) -> bool {
    results
        .send(LiveResult {
            revision,
            text,
            done,
            error,
        })
        .is_ok()
}

fn live_worker(
    paths: TranslationPaths,
    threads: usize,
    requests: Receiver<LiveRequest>,
    results: Sender<LiveResult>,
) {
    let mut engine = TranslationEngine::new(paths, threads);
    let mut pending: Option<LiveRequest> = None;

    loop {
        let mut request = match pending.take() {
            Some(request) => request,
            None => match requests.recv() {
                Ok(request) => request,
                Err(_) => break,
            },
        };
        drain_requests(&requests, &mut pending);
        if let Some(newest) = pending.take() {
            request = newest;
        }

        if request.final_pass {
            let (text, error) = match engine.translate(request.target, &request.text) {
                Ok(text) => (text, None),
                Err(error) => (String::new(), Some(error)),
            };
            if !send_result(&results, request.revision, text, true, error) {
                break;
            }
            continue;
        }

        if let Err(error) = engine.ensure_translator(request.target) {
            if !send_result(&results, request.revision, String::new(), true, Some(error)) {
                break;
            }
            continue;
        }
        let translator = match request.target {
            Target::English => engine.ru_to_en.as_ref(),
            Target::Russian => engine.en_to_ru.as_ref(),
        };
        let Some(translator) = translator else {
            if !send_result(
                &results,
                request.revision,
                String::new(),
                true,
                Some("модель перевода не загружена".to_owned()),
            ) {
                break;
            }
            continue;
        };

        let mut stream = translator.start_stream(
            &request.text,
            TranslateOptions {
                beam: 1,
                ..TranslateOptions::default()
            },
        );
        let mut last_text = String::new();
        let mut preempted = false;
        while let Some(text) = stream.next_step() {
            match requests.try_recv() {
                Ok(newer) => {
                    pending = Some(newer);
                    preempted = true;
                    break;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    preempted = true;
                    break;
                }
            }
            last_text = text.trim().to_owned();
            if !send_result(&results, request.revision, last_text.clone(), false, None) {
                return;
            }
        }
        drop(stream);
        if preempted {
            continue;
        }
        if last_text.is_empty() {
            if !send_result(
                &results,
                request.revision,
                String::new(),
                true,
                Some("модель перевода вернула пустой текст".to_owned()),
            ) {
                break;
            }
        } else if !send_result(&results, request.revision, last_text, true, None) {
            break;
        }
    }
}

fn drain_requests(requests: &Receiver<LiveRequest>, pending: &mut Option<LiveRequest>) {
    while let Ok(newer) = requests.try_recv() {
        *pending = Some(newer);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TriggerHit {
    pub target: Target,
    pub content_start: f32,
    pub next_word_known: bool,
    pub token_count: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TranslationOutcome {
    NotTriggered,
    Empty,
    Translated(String),
}

/// Lower-case words and digits for tolerant phrase matching: ASR case,
/// punctuation, repeated spaces and ё/е do not affect the trigger.
#[must_use]
pub fn phrase_tokens(value: &str) -> Vec<String> {
    value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(|part| part.to_lowercase().replace('ё', "е"))
        .collect()
}

/// Chooses the ASR language for a built-in trigger from its script.
fn phrase_language(phrase: &str) -> &'static str {
    let mut cyrillic = 0_usize;
    let mut latin = 0_usize;
    for character in phrase.chars() {
        if ('\u{0400}'..='\u{04FF}').contains(&character) {
            cyrillic += 1;
        } else if character.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    if cyrillic > 0 && cyrillic >= latin {
        "ru"
    } else {
        "en"
    }
}

fn transcribe_fragments(
    models: &Models,
    language: &str,
    audio: &[f32],
) -> Result<Vec<Fragment>, String> {
    let mut transcription = Transcription::new(models, language, tinyasr::DEFAULT_BEAM)
        .map_err(|error| format!("не удалось начать распознавание ({language}): {error}"))?;
    transcription.push(audio);
    transcription.finish();
    let mut fragments = Vec::new();
    for piece in transcription {
        fragments.extend(piece.into_iter().map(Fragment::from));
    }
    Ok(fragments)
}

fn match_prefix(fragments: &[Fragment], phrase: &str, target: Target) -> Option<TriggerHit> {
    let wanted = phrase_tokens(phrase);
    if wanted.is_empty() {
        return None;
    }

    let mut tokens: Vec<(String, usize)> = Vec::new();
    for (word_index, fragment) in fragments.iter().enumerate() {
        for token in phrase_tokens(&fragment.text) {
            tokens.push((token, word_index));
        }
    }
    if tokens.len() < wanted.len()
        || !tokens
            .iter()
            .take(wanted.len())
            .zip(&wanted)
            .all(|((actual, _), expected)| actual == expected)
    {
        return None;
    }

    let last_word_index = tokens[wanted.len() - 1].1;
    let command_end = fragments
        .get(last_word_index)
        .map_or(0.0, |fragment| fragment.end.max(0.0));
    let next_start = fragments
        .get(last_word_index + 1)
        .map(|fragment| fragment.start)
        .filter(|start| *start >= command_end);
    let content_start = next_start.unwrap_or(command_end);

    Some(TriggerHit {
        target,
        content_start,
        next_word_known: next_start.is_some(),
        token_count: wanted.len(),
    })
}

fn detect_trigger_in_fragments(
    fragments: &[Fragment],
    language: Option<&str>,
) -> Option<TriggerHit> {
    let mut best: Option<TriggerHit> = None;
    for (target, phrases) in [
        (Target::English, TO_ENGLISH_PHRASES),
        (Target::Russian, TO_RUSSIAN_PHRASES),
    ] {
        for phrase in phrases {
            if language.is_some_and(|expected| phrase_language(phrase) != expected) {
                continue;
            }
            let Some(candidate) = match_prefix(fragments, phrase, target) else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|current| candidate.token_count > current.token_count)
            {
                best = Some(candidate);
            }
        }
    }
    best
}

/// Finds a built-in command at the beginning of the live transcript.
#[must_use]
pub fn detect_live_trigger(fragments: &[Fragment]) -> Option<TriggerHit> {
    detect_trigger_in_fragments(fragments, None)
}

fn detect_trigger(models: &Models, audio: &[f32]) -> Result<Option<TriggerHit>, String> {
    let probe_len = audio.len().min(COMMAND_PROBE_SECS * SAMPLE_RATE);
    if probe_len == 0 {
        return Ok(None);
    }
    let probe = &audio[..probe_len];
    let mut best: Option<TriggerHit> = None;
    for language in ["ru", "en"] {
        let fragments = transcribe_fragments(models, language, probe)?;
        if let Some(candidate) = detect_trigger_in_fragments(&fragments, Some(language))
            && best
                .as_ref()
                .is_none_or(|current| candidate.token_count > current.token_count)
        {
            best = Some(candidate);
        }
    }
    Ok(best)
}

fn render_fragments(fragments: &[Fragment]) -> String {
    let mut out = String::new();
    for (index, fragment) in fragments.iter().enumerate() {
        if index > 0 && !fragment.join {
            out.push(' ');
        }
        out.push_str(&fragment.text);
    }
    out.trim().to_owned()
}

fn content_fragments(all_fragments: Vec<Fragment>, hit: &TriggerHit) -> Vec<Fragment> {
    let threshold = if hit.next_word_known {
        (hit.content_start - CONTENT_START_TOLERANCE_SECS).max(0.0)
    } else {
        hit.content_start
    };
    let mut fragments: Vec<Fragment> = all_fragments
        .into_iter()
        .filter(|fragment| fragment.start >= threshold)
        .collect();
    if let Some(first_text) = fragments
        .iter()
        .position(|fragment| !phrase_tokens(&fragment.text).is_empty())
    {
        fragments.drain(..first_text);
    } else {
        fragments.clear();
    }
    fragments
}

/// Fallback for a command that was only recognized when the recording ended:
/// recognizes the command and then the content in the only supported source
/// language for the requested target.
pub fn translate_recording(
    models: &Models,
    engine: Option<&mut TranslationEngine>,
    audio: &[f32],
    on_translating: impl FnOnce(),
) -> Result<TranslationOutcome, String> {
    let Some(hit) = detect_trigger(models, audio)? else {
        return Ok(TranslationOutcome::NotTriggered);
    };
    let Some(engine) = engine else {
        return Err(
            "модели перевода не найдены. Выполните npm run fetch-models перед сборкой.".to_owned(),
        );
    };

    let fragments = transcribe_fragments(models, hit.target.source(), audio)?;
    let fragments = content_fragments(fragments, &hit);
    if fragments.is_empty() {
        return Ok(TranslationOutcome::Empty);
    }
    let source_text = render_fragments(&fragments);
    if source_text.is_empty() {
        return Ok(TranslationOutcome::Empty);
    }

    on_translating();
    let translated = engine.translate(hit.target, &source_text)?;
    Ok(TranslationOutcome::Translated(translated))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(text: &str, start: f32, end: f32) -> Fragment {
        Fragment {
            text: text.to_owned(),
            join: false,
            start,
            end,
        }
    }

    #[test]
    fn built_in_phrases_cover_the_supported_commands() {
        for phrase in ["перевести на английский", "переведи на английский"]
        {
            assert!(TO_ENGLISH_PHRASES.contains(&phrase));
        }
        for phrase in ["перевести на русский", "переведи на русский"]
        {
            assert!(TO_RUSSIAN_PHRASES.contains(&phrase));
        }
    }

    #[test]
    fn normalizes_phrase_words_for_matching() {
        assert_eq!(
            phrase_tokens("Перевести, НА английский!"),
            ["перевести", "на", "английский"]
        );
        assert_eq!(phrase_tokens("ПОЁМ"), ["поем"]);
    }

    #[test]
    fn phrase_language_follows_its_script() {
        assert_eq!(phrase_language("перевести на английский"), "ru");
        assert_eq!(phrase_language("translate to English"), "en");
    }

    #[test]
    fn target_determines_only_the_opposite_source_language() {
        assert_eq!(Target::English.source(), "ru");
        assert_eq!(Target::English.language(), "en");
        assert_eq!(Target::Russian.source(), "en");
        assert_eq!(Target::Russian.language(), "ru");
    }

    #[test]
    fn matches_built_in_trigger_at_the_beginning_with_punctuation() {
        let fragments = vec![
            fragment("Перевести", 0.0, 0.6),
            fragment("на", 0.65, 0.8),
            fragment("английский,", 0.85, 1.5),
            fragment("привет.", 1.75, 2.3),
        ];
        let hit = detect_live_trigger(&fragments).expect("built-in phrase matches");
        assert_eq!(hit.target, Target::English);
        assert!((hit.content_start - 1.75).abs() < f32::EPSILON);
        assert!(hit.next_word_known);
    }

    #[test]
    fn matches_each_short_imperative_trigger() {
        for (phrase, target) in [
            ("переведи на английский", Target::English),
            ("переведи на русский", Target::Russian),
        ] {
            let fragments: Vec<Fragment> = phrase
                .split(' ')
                .enumerate()
                .map(|(index, text)| fragment(text, index as f32, index as f32 + 0.5))
                .collect();
            let hit = detect_live_trigger(&fragments).expect("phrase matches");
            assert_eq!(hit.target, target);
        }
    }

    #[test]
    fn matches_an_english_trigger_ignoring_case() {
        let fragments = vec![
            fragment("Translate", 0.0, 0.5),
            fragment("to", 0.55, 0.7),
            fragment("Russian:", 0.75, 1.4),
            fragment("Hello", 1.7, 2.2),
        ];
        let hit = detect_live_trigger(&fragments).expect("English phrase matches");
        assert_eq!(hit.target, Target::Russian);
    }

    #[test]
    fn does_not_match_a_phrase_in_the_middle_or_without_content() {
        let middle = vec![
            fragment("Привет.", 0.0, 0.5),
            fragment("Перевести", 0.6, 1.1),
            fragment("на", 1.15, 1.3),
            fragment("английский.", 1.35, 2.0),
        ];
        assert!(detect_live_trigger(&middle).is_none());

        let command_only = vec![
            fragment("Перевести", 0.0, 0.6),
            fragment("на", 0.65, 0.8),
            fragment("английский.", 0.85, 1.5),
        ];
        let hit = detect_live_trigger(&command_only).expect("command without content matches");
        assert!(!hit.next_word_known);
        assert!((hit.content_start - 1.5).abs() < f32::EPSILON);
    }

    #[test]
    fn drops_recognized_command_words_before_the_content_boundary() {
        let hit = TriggerHit {
            target: Target::Russian,
            content_start: 1.8,
            next_word_known: true,
            token_count: 3,
        };
        let source = vec![
            fragment("Perevesti", 0.0, 0.6),
            fragment("na", 0.65, 0.8),
            fragment("russkiy", 0.85, 1.5),
            fragment("Hello,", 1.8, 2.2),
            fragment("world!", 2.25, 2.8),
        ];
        let selected = content_fragments(source, &hit);
        assert_eq!(render_fragments(&selected), "Hello, world!");
    }

    #[test]
    fn drops_leading_punctuation_only_words_from_content() {
        let hit = TriggerHit {
            target: Target::English,
            content_start: 1.2,
            next_word_known: true,
            token_count: 3,
        };
        let source = vec![
            fragment("...", 1.15, 1.2),
            fragment("Привет,", 1.2, 1.8),
            fragment("мир!", 1.85, 2.4),
        ];
        let selected = content_fragments(source, &hit);
        assert_eq!(render_fragments(&selected), "Привет, мир!");
    }

    #[test]
    fn translates_sample_text_when_bundled_models_are_present() -> Result<(), String> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("models")
            .join("translation");
        let paths = TranslationPaths::from_dir(&dir);
        if !paths.all_exist() {
            return Ok(());
        }
        let mut engine = TranslationEngine::new(paths, 2);
        let english = engine.translate(Target::English, "Привет, как дела?")?;
        let russian = engine.translate(Target::Russian, "Hello, how are you?")?;
        assert!(!english.is_empty());
        assert!(!russian.is_empty());
        println!("ru -> en: {english}");
        println!("en -> ru: {russian}");
        Ok(())
    }
}
