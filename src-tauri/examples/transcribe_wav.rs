//! Developer helper: transcribe a 16 kHz mono PCM16 WAV through tinyasr.
//!
//! ```text
//! cargo run --example transcribe_wav -- path/to/audio.wav
//! ```

use tinyasr::lid::Model as LanguageModel;
use tinyasr::{Event, Models, Session, Word};

fn main() -> Result<(), String> {
    let path = std::env::args()
        .nth(1)
        .ok_or_else(|| "usage: transcribe_wav <path.wav>".to_owned())?;
    let bytes = std::fs::read(&path).map_err(|error| format!("{path}: {error}"))?;
    let samples = read_pcm16_mono_16k(&bytes)?;
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let mut models = Models::load_file(
        format!("{manifest_dir}/resources/models/en-ru-uk.tzf"),
        format!("{manifest_dir}/resources/models/silero_vad.onnx"),
    )
    .map_err(str::to_owned)?;
    let threads = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1)
        .clamp(1, 4);
    models.set_threads(threads);

    let vad_bytes = std::fs::read(format!("{manifest_dir}/resources/models/silero_vad.onnx"))
        .map_err(|error| format!("silero_vad.onnx: {error}"))?;
    let mut language_model =
        LanguageModel::from_file(format!("{manifest_dir}/resources/models/tinylid.bin"))
            .map_err(str::to_owned)?;
    language_model.set_vad(&vad_bytes).map_err(str::to_owned)?;
    language_model.set_threads(threads);

    let available = models.langs();
    let mut candidates: Vec<&str> = Vec::new();
    for preferred in ["ru", "en", "uk"] {
        if let Some(language) = available.iter().copied().find(|item| *item == preferred) {
            candidates.push(language);
        }
    }
    for language in available {
        if !candidates.contains(&language) {
            candidates.push(language);
        }
    }
    if candidates.is_empty() {
        return Err("the ASR model has no languages".to_owned());
    }

    // Mirror the app: wait for enough speech, require a confident language,
    // and only then create the ASR session. A short clip gets one last look
    // with whatever text is available when it ends.
    let mut language = None;
    let mut confidence = 0.0;
    let mut end = samples.len().min(24_000);
    if end > 0 {
        loop {
            if let Some((detected, score)) = language_model.detect(&samples[..end], &candidates)
                && score >= 0.5
            {
                language = Some(detected);
                confidence = score;
                break;
            }
            if end == samples.len() {
                break;
            }
            end = (end + 8_000).min(samples.len());
        }
    }
    let language = match language {
        Some(language) => language,
        None => {
            let detected = if samples.is_empty() {
                None
            } else {
                language_model.detect(&samples, &candidates)
            };
            match detected {
                Some((language, score)) => {
                    confidence = score;
                    language
                }
                None => candidates[0].to_owned(),
            }
        }
    };
    println!("language: {language} (p={confidence:.2})");

    let mut session = Session::new(&models, &language, tinyasr::Options::default())?;
    let mut committed: Vec<Word> = Vec::new();

    for chunk in samples.chunks(1_600) {
        for event in session.push(chunk) {
            describe(&event, &mut committed);
        }
    }
    for event in session.finish() {
        describe(&event, &mut committed);
    }

    println!("\nFINAL: {}", render(&committed));
    Ok(())
}

fn describe(event: &Event, committed: &mut Vec<Word>) {
    match event {
        Event::Commit(words) => {
            committed.extend(words.iter().cloned());
            println!("commit: {}", render(words));
        }
        Event::Partial { open, tail } => {
            let words: Vec<Word> = open.iter().chain(tail).cloned().collect();
            println!("partial: {}", render(&words));
        }
        Event::Replace(words) => {
            *committed = words.clone();
            println!("replace: {}", render(words));
        }
        Event::Eou { at, p } => println!("eou at {at:.2}s p={p:.2}"),
    }
}

fn render(words: &[Word]) -> String {
    let mut out = String::new();
    for (index, word) in words.iter().enumerate() {
        if index > 0 && !word.join {
            out.push(' ');
        }
        out.push_str(&word.text);
    }
    out
}

fn read_pcm16_mono_16k(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_owned());
    }
    let mut cursor = 12_usize;
    let mut saw_format = false;
    while cursor + 8 <= bytes.len() {
        let id = &bytes[cursor..cursor + 4];
        let size = u32::from_le_bytes(
            bytes[cursor + 4..cursor + 8]
                .try_into()
                .map_err(|_| "invalid chunk size".to_owned())?,
        ) as usize;
        let start = cursor + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "truncated wav chunk".to_owned())?;
        match id {
            b"fmt " => {
                if size < 16 {
                    return Err("short fmt chunk".to_owned());
                }
                let format = u16::from_le_bytes([bytes[start], bytes[start + 1]]);
                let channels = u16::from_le_bytes([bytes[start + 2], bytes[start + 3]]);
                let rate = u32::from_le_bytes(
                    bytes[start + 4..start + 8]
                        .try_into()
                        .map_err(|_| "invalid sample rate".to_owned())?,
                );
                let bits = u16::from_le_bytes([bytes[start + 14], bytes[start + 15]]);
                if format != 1 || channels != 1 || rate != 16_000 || bits != 16 {
                    return Err(format!(
                        "need PCM16 mono 16 kHz, got format={format} channels={channels} rate={rate} bits={bits}"
                    ));
                }
                saw_format = true;
            }
            b"data" => {
                if !saw_format {
                    return Err("data before fmt".to_owned());
                }
                return Ok(bytes[start..end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32_768.0)
                    .collect());
            }
            _ => {}
        }
        cursor = end + (size & 1);
    }
    Err("no data chunk".to_owned())
}
