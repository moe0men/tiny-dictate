//! Always-on local voice activation for configurable phrases.
//!
//! The worker keeps a short rolling buffer of microphone audio, periodically
//! transcribes it with beam 1, and waits for the phrases from settings.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use tinyasr::{Models, Transcription};

use crate::audio::{self, StreamResampler};
use crate::controller;
use crate::dictation::{self, ModelPaths};
use crate::state::{AppShared, Phase, lock};
use crate::translation::phrase_tokens;

pub const DEFAULT_WAKE_PHRASE: &str = "диктофон";
const WORKER_POLL: Duration = Duration::from_millis(12);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const SAMPLE_RATE: usize = 16_000;
const WAKE_WINDOW_SECONDS: usize = 4;
const DECODE_INTERVAL_SAMPLES: usize = 9_600;
const SPEECH_PEAK_THRESHOLD: f32 = 0.004;

#[derive(Debug)]
pub enum WakeCmd {
    Configure {
        enabled: bool,
        microphone: Option<String>,
        phrases: Vec<String>,
    },
}

enum ListenExit {
    Reconfigure(WakeCmd),
    Retry,
    Closed,
}

/// Splits the comma-separated setting into usable phrases. Empty pieces,
/// pieces without letters or digits, and duplicates are skipped.
#[must_use]
pub fn parse_wake_phrases(input: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for phrase in input.split(',') {
        let phrase = phrase.trim();
        if phrase.is_empty() {
            continue;
        }
        let key = phrase_tokens(phrase).join(" ");
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        result.push(phrase.to_owned());
    }
    result
}

/// Stores wake phrases in a stable comma-separated form. An empty or unusable
/// value returns the default «диктофон».
#[must_use]
pub fn normalize_wake_phrases(input: &str) -> String {
    let phrases = parse_wake_phrases(input);
    if phrases.is_empty() {
        DEFAULT_WAKE_PHRASE.to_owned()
    } else {
        phrases.join(", ")
    }
}

/// Tokenized activation phrases. Built once per configuration so every
/// periodic recognition pass only tokenizes the recognized text.
#[derive(Clone, Debug)]
struct WakeMatcher {
    phrases: Vec<Vec<String>>,
}

impl WakeMatcher {
    fn new(phrases: &[String]) -> Self {
        let mut prepared: Vec<Vec<String>> = phrases
            .iter()
            .map(|phrase| phrase_tokens(phrase))
            .filter(|tokens| !tokens.is_empty())
            .collect();
        if prepared.is_empty() {
            prepared.push(phrase_tokens(DEFAULT_WAKE_PHRASE));
        }
        Self { phrases: prepared }
    }

    fn matches(&self, text: &str) -> bool {
        let tokens = phrase_tokens(text);
        if tokens.is_empty() {
            return false;
        }
        self.phrases.iter().any(|wanted| {
            wanted.len() <= tokens.len()
                && tokens
                    .windows(wanted.len())
                    .any(|window| window == wanted.as_slice())
        })
    }
}

/// Starts the persistent wake-word worker. It opens the microphone only while
/// voice activation is enabled and pauses listening during dictation.
///
/// # Errors
///
/// Returns a message when the worker thread cannot be spawned.
pub fn spawn(shared: Arc<AppShared>, paths: ModelPaths) -> Result<Sender<WakeCmd>, String> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("tiny-dictate-wake".to_owned())
        .spawn(move || worker_main(shared, receiver, paths))
        .map_err(|error| format!("не удалось запустить голосовую активацию: {error}"))?;
    Ok(sender)
}

fn worker_main(shared: Arc<AppShared>, receiver: Receiver<WakeCmd>, paths: ModelPaths) {
    let mut enabled = false;
    let mut microphone = None;
    let mut phrases = vec![DEFAULT_WAKE_PHRASE.to_owned()];
    let mut models: Option<Arc<Models>> = None;

    loop {
        if !enabled {
            match receiver.recv() {
                Ok(WakeCmd::Configure {
                    enabled: next_enabled,
                    microphone: next_microphone,
                    phrases: next_phrases,
                }) => {
                    enabled = next_enabled;
                    microphone = next_microphone;
                    phrases = next_phrases;
                }
                Err(_) => break,
            }
            continue;
        }

        if models.is_none() {
            match dictation::load_shared_models(&paths) {
                Ok(loaded) => models = Some(loaded),
                Err(error) => {
                    eprintln!("wake: {error}");
                    match receiver.recv_timeout(RETRY_DELAY) {
                        Ok(WakeCmd::Configure {
                            enabled: next_enabled,
                            microphone: next_microphone,
                            phrases: next_phrases,
                        }) => {
                            enabled = next_enabled;
                            microphone = next_microphone;
                            phrases = next_phrases;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    continue;
                }
            }
        }

        let Some(model_ref) = models.as_deref() else {
            continue;
        };
        let matcher = WakeMatcher::new(&phrases);
        match listen(
            &shared,
            model_ref,
            microphone.as_deref(),
            &matcher,
            &receiver,
        ) {
            ListenExit::Reconfigure(WakeCmd::Configure {
                enabled: next_enabled,
                microphone: next_microphone,
                phrases: next_phrases,
            }) => {
                enabled = next_enabled;
                microphone = next_microphone;
                phrases = next_phrases;
            }
            ListenExit::Retry => {}
            ListenExit::Closed => break,
        }
    }
}

fn listen(
    shared: &Arc<AppShared>,
    models: &Models,
    microphone: Option<&str>,
    matcher: &WakeMatcher,
    receiver: &Receiver<WakeCmd>,
) -> ListenExit {
    let (audio_tx, audio_rx) = mpsc::channel();
    let capture = match audio::start_capture(audio_tx, microphone) {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("wake: {error}");
            return wait_for_command(receiver);
        }
    };
    let mut resampler = match StreamResampler::new(capture.sample_rate) {
        Ok(resampler) => resampler,
        Err(error) => {
            eprintln!("wake: {error}");
            drop(capture);
            return wait_for_command(receiver);
        }
    };

    let window_samples = WAKE_WINDOW_SECONDS * SAMPLE_RATE;
    let mut rolling = Vec::<f32>::with_capacity(window_samples);
    let mut since_decode = 0_usize;
    let mut paused = false;

    loop {
        let phase = lock(&shared.status).phase;
        if !matches!(phase, Phase::Idle | Phase::Error) {
            if !paused {
                paused = true;
                rolling.clear();
                since_decode = 0;
                while audio_rx.try_recv().is_ok() {}
            }
            match receiver.recv_timeout(WORKER_POLL) {
                Ok(command) => return ListenExit::Reconfigure(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return ListenExit::Closed,
            }
            continue;
        }

        if paused {
            paused = false;
            rolling.clear();
            since_decode = 0;
            while audio_rx.try_recv().is_ok() {}
        }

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
                    rolling.extend_from_slice(&resampled);
                    if rolling.len() > window_samples {
                        let excess = rolling.len() - window_samples;
                        rolling.drain(..excess);
                    }
                    since_decode += resampled.len();
                    if !has_speech(&rolling) {
                        since_decode = 0;
                        continue;
                    }
                    if since_decode < DECODE_INTERVAL_SAMPLES {
                        continue;
                    }
                    since_decode = 0;
                    let text = match transcribe_rolling(models, &rolling) {
                        Ok(text) => text,
                        Err(error) => {
                            eprintln!("wake: {error}");
                            drop(resampler);
                            drop(capture);
                            return wait_for_command(receiver);
                        }
                    };
                    if matcher.matches(&text) {
                        let phase = lock(&shared.status).phase;
                        if matches!(phase, Phase::Idle | Phase::Error) {
                            controller::toggle(shared);
                        }
                        rolling.clear();
                        since_decode = 0;
                        paused = true;
                        while audio_rx.try_recv().is_ok() {}
                        break;
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        match receiver.recv_timeout(WORKER_POLL) {
            Ok(command) => return ListenExit::Reconfigure(command),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ListenExit::Closed,
        }
    }
}

fn transcribe_rolling(models: &Models, samples: &[f32]) -> Result<String, String> {
    let mut transcription = Transcription::new(models, "ru", 1)
        .map_err(|error| format!("не удалось запустить прослушивание: {error}"))?;
    transcription.push(samples);
    transcription.finish();
    let mut text = String::new();
    for piece in transcription {
        for word in piece {
            if !text.is_empty() && !word.join {
                text.push(' ');
            }
            text.push_str(&word.text);
        }
    }
    Ok(text)
}

fn has_speech(samples: &[f32]) -> bool {
    samples
        .iter()
        .any(|sample| sample.abs() >= SPEECH_PEAK_THRESHOLD)
}

fn wait_for_command(receiver: &Receiver<WakeCmd>) -> ListenExit {
    match receiver.recv_timeout(RETRY_DELAY) {
        Ok(command) => ListenExit::Reconfigure(command),
        Err(RecvTimeoutError::Timeout) => ListenExit::Retry,
        Err(RecvTimeoutError::Disconnected) => ListenExit::Closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(text: &str, phrases: &[&str]) -> bool {
        let phrases: Vec<String> = phrases.iter().map(|phrase| (*phrase).to_owned()).collect();
        WakeMatcher::new(&phrases).matches(text)
    }

    #[test]
    fn detects_wake_word_with_case_and_punctuation() {
        assert!(matches("Диктофон", &[]));
        assert!(matches("диктофон, начни запись", &[]));
        assert!(matches("Пожалуйста, диктофон!", &[]));
    }

    #[test]
    fn does_not_trigger_on_other_words() {
        assert!(!matches("диктофона", &[]));
        assert!(!matches("диктовка", &[]));
        assert!(!matches("", &[]));
    }

    #[test]
    fn custom_phrases_replace_the_default() {
        assert!(matches("Джаревис", &["джаревис", "алиса"]));
        assert!(matches("Алиса, начни запись", &["джаревис", "алиса"]));
        assert!(!matches("диктофон", &["джаревис", "алиса"]));
        assert!(!matches("алисы", &["джаревис", "алиса"]));
    }

    #[test]
    fn matches_a_multi_word_phrase_in_order() {
        assert!(matches("пожалуйста, эй алиса", &["эй алиса"]));
        assert!(!matches("алиса, эй", &["эй алиса"]));
        assert!(!matches("алиса", &["эй алиса"]));
    }

    #[test]
    fn normalizes_the_phrase_list() {
        assert_eq!(normalize_wake_phrases(""), "диктофон");
        assert_eq!(normalize_wake_phrases(" ,, "), "диктофон");
        assert_eq!(
            normalize_wake_phrases(" Джаревис ,, Алиса, джаревис "),
            "Джаревис, Алиса"
        );
        assert_eq!(normalize_wake_phrases("!!!, алиса"), "алиса");
    }
}
