//! Always-on local voice activation for the word «диктофон».
//!
//! The worker keeps a short rolling buffer of microphone audio, periodically
//! transcribes it with beam 1, and waits only for the built-in wake word.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use tinyasr::{Models, Transcription};

use crate::audio::{self, StreamResampler};
use crate::controller;
use crate::dictation::{self, ModelPaths};
use crate::state::{AppShared, Phase, lock};

const WAKE_WORD: &str = "диктофон";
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
    },
}

enum ListenExit {
    Reconfigure(WakeCmd),
    Retry,
    Closed,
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
    let mut models: Option<Arc<Models>> = None;

    loop {
        if !enabled {
            match receiver.recv() {
                Ok(WakeCmd::Configure {
                    enabled: next_enabled,
                    microphone: next_microphone,
                }) => {
                    enabled = next_enabled;
                    microphone = next_microphone;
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
                        }) => {
                            enabled = next_enabled;
                            microphone = next_microphone;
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
        match listen(&shared, model_ref, microphone.as_deref(), &receiver) {
            ListenExit::Reconfigure(WakeCmd::Configure {
                enabled: next_enabled,
                microphone: next_microphone,
            }) => {
                enabled = next_enabled;
                microphone = next_microphone;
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
                    if contains_wake_word(&text) {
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

/// A phrase triggers when the recognized text contains the word «диктофон».
#[must_use]
pub fn contains_wake_word(text: &str) -> bool {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .any(|part| part.to_lowercase().replace('ё', "е") == WAKE_WORD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_wake_word_with_case_and_punctuation() {
        assert!(contains_wake_word("Диктофон"));
        assert!(contains_wake_word("диктофон, начни запись"));
        assert!(contains_wake_word("Пожалуйста, диктофон!"));
    }

    #[test]
    fn does_not_trigger_on_other_words() {
        assert!(!contains_wake_word("диктофона"));
        assert!(!contains_wake_word("диктовка"));
        assert!(!contains_wake_word(""));
    }
}
