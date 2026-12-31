//! Offline command-triggered translation between Russian and English.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tinyasr::{Models, Transcription, Word};
use tinytranslate::{SharedCore, TranslateOptions, Translator};

const SAMPLE_RATE: usize = 16_000;
const COMMAND_PROBE_SECS: usize = 10;
const MAX_PHRASE_CHARS: usize = 80;
const CONTENT_START_TOLERANCE_SECS: f32 = 0.08;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslationConfig {
    pub to_english_phrase: String,
    pub to_russian_phrase: String,
}

impl TranslationConfig {
    #[must_use]
    pub fn from_settings(settings: &crate::settings::Settings) -> Option<Self> {
        settings.translation_enabled.then(|| Self {
            to_english_phrase: settings.translate_to_english_phrase.clone(),
            to_russian_phrase: settings.translate_to_russian_phrase.clone(),
        })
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

/// Lazily loaded tinytranslate packs. The worker owns this struct and reuses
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

    fn translate(&mut self, target: Target, text: &str) -> Result<String, String> {
        self.ensure_translator(target)?;
        let translator = match target {
            Target::English => self.ru_to_en.as_ref(),
            Target::Russian => self.en_to_ru.as_ref(),
        }
        .ok_or_else(|| "модель перевода не загружена".to_owned())?;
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

#[derive(Clone, Debug, PartialEq)]
struct PhraseMatch {
    target: Target,
    command_end: f32,
    content_start: f32,
    next_word_known: bool,
    token_count: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TranslationOutcome {
    NotTriggered,
    Empty,
    Translated(String),
}

/// The phrase shown in settings is trimmed and spaces inside it are collapsed.
#[must_use]
pub fn normalize_phrase(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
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

#[must_use]
pub fn phrases_equivalent(first: &str, second: &str) -> bool {
    let first = phrase_tokens(first);
    let second = phrase_tokens(second);
    !first.is_empty() && first == second
}

/// Restores valid defaults for a saved value that is empty, too long or
/// contains no letters/digits. UI edits are validated before they are saved.
#[must_use]
pub fn sanitize_phrase(value: &str, default: &str) -> String {
    let normalized = normalize_phrase(value);
    if normalized.is_empty()
        || normalized.chars().count() > MAX_PHRASE_CHARS
        || phrase_tokens(&normalized).is_empty()
    {
        default.to_owned()
    } else {
        normalized
    }
}

pub fn validate_phrases(to_english: &str, to_russian: &str) -> Result<(), String> {
    for (value, label) in [(to_english, "на английский"), (to_russian, "на русский")]
    {
        let normalized = normalize_phrase(value);
        if normalized.is_empty() {
            return Err(format!("Фраза «{label}» не может быть пустой."));
        }
        if normalized.chars().count() > MAX_PHRASE_CHARS {
            return Err(format!(
                "Фраза «{label}» длиннее {MAX_PHRASE_CHARS} символов."
            ));
        }
        if phrase_tokens(&normalized).is_empty() {
            return Err(format!("Фраза «{label}» должна содержать буквы или цифры."));
        }
    }
    if phrases_equivalent(to_english, to_russian) {
        return Err("Фразы для английского и русского должны различаться.".to_owned());
    }
    Ok(())
}

/// Chooses the ASR language for a user-configured trigger from its script.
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

fn transcribe_words(models: &Models, language: &str, audio: &[f32]) -> Result<Vec<Word>, String> {
    let mut transcription = Transcription::new(models, language, tinyasr::DEFAULT_BEAM)
        .map_err(|error| format!("не удалось начать распознавание ({language}): {error}"))?;
    transcription.push(audio);
    transcription.finish();
    let mut words = Vec::new();
    for piece in transcription {
        words.extend(piece);
    }
    Ok(words)
}

fn match_phrase(words: &[Word], phrase: &str, target: Target) -> Option<PhraseMatch> {
    let wanted = phrase_tokens(phrase);
    if wanted.is_empty() {
        return None;
    }

    let mut tokens: Vec<(String, usize)> = Vec::new();
    for (word_index, word) in words.iter().enumerate() {
        for token in phrase_tokens(&word.text) {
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
    let command_end = words
        .get(last_word_index)
        .map_or(0.0, |word| word.end.max(0.0));
    let next_word_known = words
        .get(last_word_index + 1)
        .map(|word| word.start)
        .is_some_and(|start| start >= command_end);
    let content_start = if next_word_known {
        words[last_word_index + 1].start
    } else {
        command_end
    };

    Some(PhraseMatch {
        target,
        command_end,
        content_start,
        next_word_known,
        token_count: wanted.len(),
    })
}

fn detect_trigger(
    models: &Models,
    audio: &[f32],
    config: &TranslationConfig,
) -> Result<Option<PhraseMatch>, String> {
    let probe_len = audio.len().min(COMMAND_PROBE_SECS * SAMPLE_RATE);
    if probe_len == 0 {
        return Ok(None);
    }
    let probe = &audio[..probe_len];
    let to_english_language = phrase_language(&config.to_english_phrase);
    let to_russian_language = phrase_language(&config.to_russian_phrase);
    let languages = if to_english_language == to_russian_language {
        vec![to_english_language]
    } else {
        vec![to_english_language, to_russian_language]
    };

    let mut passes = Vec::with_capacity(languages.len());
    for language in languages {
        passes.push((language, transcribe_words(models, language, probe)?));
    }

    let mut best: Option<PhraseMatch> = None;
    for (target, phrase) in [
        (Target::English, config.to_english_phrase.as_str()),
        (Target::Russian, config.to_russian_phrase.as_str()),
    ] {
        let language = phrase_language(phrase);
        let Some((_, words)) = passes.iter().find(|(candidate, _)| *candidate == language) else {
            continue;
        };
        let Some(candidate) = match_phrase(words, phrase, target) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|current| candidate.token_count > current.token_count)
        {
            best = Some(candidate);
        }
    }
    Ok(best)
}

fn render_words(words: &[Word]) -> String {
    let mut out = String::new();
    for (index, word) in words.iter().enumerate() {
        if index > 0 && !word.join {
            out.push(' ');
        }
        out.push_str(&word.text);
    }
    out.trim().to_owned()
}

fn content_words(all_words: Vec<Word>, hit: &PhraseMatch) -> Vec<Word> {
    let threshold = if hit.next_word_known {
        (hit.content_start - CONTENT_START_TOLERANCE_SECS).max(0.0)
    } else {
        hit.content_start
    };
    let mut words: Vec<Word> = all_words
        .into_iter()
        .filter(|word| word.start >= threshold)
        .collect();
    if let Some(first_text) = words
        .iter()
        .position(|word| !phrase_tokens(&word.text).is_empty())
    {
        words.drain(..first_text);
    } else {
        words.clear();
    }
    words
}

/// Recognizes the command and then the content in the only supported source
/// language for the requested target. The temporary audio buffer is owned by
/// the dictation worker and is dropped after the recording.
pub fn translate_recording(
    models: &Models,
    engine: Option<&mut TranslationEngine>,
    config: &TranslationConfig,
    audio: &[f32],
    on_translating: impl FnOnce(),
) -> Result<TranslationOutcome, String> {
    let Some(hit) = detect_trigger(models, audio, config)? else {
        return Ok(TranslationOutcome::NotTriggered);
    };
    let Some(engine) = engine else {
        return Err(
            "модели перевода не найдены. Выполните npm run fetch-models перед сборкой.".to_owned(),
        );
    };

    let words = transcribe_words(models, hit.target.source(), audio)?;
    let words = content_words(words, &hit);
    if words.is_empty() {
        return Ok(TranslationOutcome::Empty);
    }
    let source_text = render_words(&words);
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

    fn word(text: &str, start: f32, end: f32) -> Word {
        Word {
            text: text.to_owned(),
            start,
            end,
            join: false,
        }
    }

    #[test]
    fn normalizes_phrase_for_matching_and_display() {
        assert_eq!(
            normalize_phrase("  Перевести   на\tанглийский  "),
            "Перевести на английский"
        );
        assert_eq!(
            phrase_tokens("Перевести, НА английский!"),
            ["перевести", "на", "английский"]
        );
        assert_eq!(phrase_tokens("ПОЁМ"), ["поем"]);
        assert!(phrases_equivalent(
            "перевести на английский",
            "ПЕРЕВЕСТИ на английский!"
        ));
    }

    #[test]
    fn validates_custom_phrases() {
        assert!(validate_phrases("translate to English", "translate to Russian").is_ok());
        assert!(validate_phrases("", "translate to Russian").is_err());
        assert!(validate_phrases("translate", "Translate!").is_err());
        assert!(validate_phrases("...", "translate to Russian").is_err());
        assert!(validate_phrases(&"а".repeat(MAX_PHRASE_CHARS + 1), "на русский").is_err());
        assert_eq!(sanitize_phrase("  ", "default"), "default");
        assert_eq!(
            sanitize_phrase("  новая   фраза ", "default"),
            "новая фраза"
        );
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
    fn matches_a_trigger_at_the_beginning_with_punctuation() {
        let words = vec![
            word("Перевести", 0.0, 0.6),
            word("на", 0.65, 0.8),
            word("английский,", 0.85, 1.5),
            word("привет.", 1.75, 2.3),
        ];
        let hit = match_phrase(&words, "перевести на английский", Target::English)
            .expect("default phrase matches");
        assert_eq!(hit.target, Target::English);
        assert!((hit.command_end - 1.5).abs() < f32::EPSILON);
        assert!((hit.content_start - 1.75).abs() < f32::EPSILON);
        assert!(hit.next_word_known);
    }

    #[test]
    fn matches_an_english_trigger_ignoring_case() {
        let words = vec![
            word("Translate", 0.0, 0.5),
            word("to", 0.55, 0.7),
            word("Russian:", 0.75, 1.4),
            word("Hello", 1.7, 2.2),
        ];
        let hit = match_phrase(&words, "translate to russian", Target::Russian)
            .expect("custom English phrase matches");
        assert_eq!(hit.target, Target::Russian);
    }

    #[test]
    fn does_not_match_a_phrase_in_the_middle_or_without_content() {
        let middle = vec![
            word("Привет.", 0.0, 0.5),
            word("Перевести", 0.6, 1.1),
            word("на", 1.15, 1.3),
            word("английский.", 1.35, 2.0),
        ];
        assert!(match_phrase(&middle, "перевести на английский", Target::English).is_none());

        let command_only = vec![
            word("Перевести", 0.0, 0.6),
            word("на", 0.65, 0.8),
            word("английский.", 0.85, 1.5),
        ];
        let hit = match_phrase(&command_only, "перевести на английский", Target::English)
            .expect("command without content matches");
        assert!(!hit.next_word_known);
        assert!((hit.content_start - hit.command_end).abs() < f32::EPSILON);
    }

    #[test]
    fn drops_recognized_command_words_before_the_content_boundary() {
        let hit = PhraseMatch {
            target: Target::Russian,
            command_end: 1.5,
            content_start: 1.8,
            next_word_known: true,
            token_count: 3,
        };
        let source = vec![
            word("Perevesti", 0.0, 0.6),
            word("na", 0.65, 0.8),
            word("russkiy", 0.85, 1.5),
            word("Hello,", 1.8, 2.2),
            word("world!", 2.25, 2.8),
        ];
        let selected = content_words(source, &hit);
        assert_eq!(render_words(&selected), "Hello, world!");
    }

    #[test]
    fn drops_leading_punctuation_only_words_from_content() {
        let hit = PhraseMatch {
            target: Target::English,
            command_end: 1.0,
            content_start: 1.2,
            next_word_known: true,
            token_count: 3,
        };
        let source = vec![
            word("...", 1.15, 1.2),
            word("Привет,", 1.2, 1.8),
            word("мир!", 1.85, 2.4),
        ];
        let selected = content_words(source, &hit);
        assert_eq!(render_words(&selected), "Привет, мир!");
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
