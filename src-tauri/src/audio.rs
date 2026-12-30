//! Microphone capture and conversion to the 16 kHz mono input tinyasr expects.

use std::sync::mpsc::Sender;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

const TARGET_SAMPLE_RATE: u32 = 16_000;
const RESAMPLE_CHUNK: usize = 1024;

pub struct Capture {
    /// Kept alive for as long as recording runs; dropping it stops the microphone.
    pub _stream: Stream,
    pub sample_rate: u32,
}

/// Lists the names of the available input devices without duplicates.
///
/// # Errors
///
/// Returns a message when the audio host cannot enumerate its input devices.
pub fn input_devices() -> Result<Vec<String>, String> {
    let host = cpal::default_host();
    let devices = host
        .input_devices()
        .map_err(|error| format!("не удалось получить список микрофонов: {error}"))?;
    let mut names = Vec::new();
    for device in devices {
        let Ok(name) = device.name() else {
            continue;
        };
        let name = name.trim().to_owned();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Opens the requested input device (or the system default) and starts delivering
/// mono `f32` frames.
///
/// # Errors
///
/// Returns a message when the selected device is unavailable, its format is not
/// supported, or the stream cannot be opened or started.
pub fn start_capture(sender: Sender<Vec<f32>>, requested: Option<&str>) -> Result<Capture, String> {
    let host = cpal::default_host();
    let device = match requested.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => {
            let devices = host
                .input_devices()
                .map_err(|error| format!("не удалось получить список микрофонов: {error}"))?;
            devices
                .filter_map(|device| match device.name() {
                    Ok(device_name) if device_name.trim() == name => Some(device),
                    _ => None,
                })
                .next()
                .ok_or_else(|| format!("выбранный микрофон недоступен: {name}"))?
        }
        None => host
            .default_input_device()
            .ok_or_else(|| "микрофон не найден".to_owned())?,
    };
    let supported = device
        .default_input_config()
        .map_err(|error| format!("не удалось прочитать настройки микрофона: {error}"))?;
    let sample_format = supported.sample_format();
    let sample_rate = supported.sample_rate().0;
    let config: cpal::StreamConfig = supported.config();
    let channels = config.channels;
    if channels == 0 {
        return Err("микрофон вернул неверное число каналов".to_owned());
    }

    let stream = match sample_format {
        SampleFormat::F32 => build_stream::<f32>(&device, &config, sender, channels),
        SampleFormat::I16 => build_stream::<i16>(&device, &config, sender, channels),
        SampleFormat::U16 => build_stream::<u16>(&device, &config, sender, channels),
        SampleFormat::I32 => build_stream::<i32>(&device, &config, sender, channels),
        SampleFormat::F64 => build_stream::<f64>(&device, &config, sender, channels),
        SampleFormat::I8 => build_stream::<i8>(&device, &config, sender, channels),
        SampleFormat::U8 => build_stream::<u8>(&device, &config, sender, channels),
        other => return Err(format!("формат микрофона {other} пока не поддерживается")),
    }
    .map_err(|error| format!("не удалось открыть микрофон: {error}"))?;

    stream
        .play()
        .map_err(|error| format!("не удалось запустить микрофон: {error}"))?;

    Ok(Capture {
        _stream: stream,
        sample_rate,
    })
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sender: Sender<Vec<f32>>,
    channels: u16,
) -> Result<Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(channels.max(1));
    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let mut mono = Vec::with_capacity(data.len() / channels);
            for frame in data.chunks(channels) {
                if frame.is_empty() {
                    continue;
                }
                let mut sum = 0.0_f32;
                for sample in frame {
                    sum += f32::from_sample(*sample);
                }
                mono.push(sum / frame.len() as f32);
            }
            let _ = sender.send(mono);
        },
        |error| eprintln!("audio input: {error}"),
        None,
    )
}

/// Streaming resampler from the device rate to 16 kHz.
pub struct StreamResampler {
    inner: Option<SincFixedIn<f32>>,
    pending: Vec<f32>,
}

impl StreamResampler {
    /// # Errors
    ///
    /// Returns a message when the rate is invalid or the sinc resampler cannot be built.
    pub fn new(device_rate: u32) -> Result<Self, String> {
        if device_rate == TARGET_SAMPLE_RATE {
            return Ok(Self {
                inner: None,
                pending: Vec::new(),
            });
        }
        if device_rate == 0 {
            return Err("микрофон вернул частоту 0".to_owned());
        }
        let parameters = SincInterpolationParameters {
            sinc_len: 128,
            f_cutoff: 0.95,
            oversampling_factor: 256,
            interpolation: SincInterpolationType::Linear,
            window: WindowFunction::BlackmanHarris2,
        };
        let ratio = f64::from(TARGET_SAMPLE_RATE) / f64::from(device_rate);
        let inner = SincFixedIn::<f32>::new(ratio, 2.0, parameters, RESAMPLE_CHUNK, 1)
            .map_err(|error| format!("не удалось подготовить ресемплер: {error}"))?;
        Ok(Self {
            inner: Some(inner),
            pending: Vec::new(),
        })
    }

    /// Buffers input and returns the 16 kHz samples available after this call.
    #[must_use]
    pub fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        let Some(resampler) = self.inner.as_mut() else {
            return samples.to_vec();
        };
        self.pending.extend_from_slice(samples);
        let mut output = Vec::new();
        while self.pending.len() >= RESAMPLE_CHUNK {
            let chunk: Vec<f32> = self.pending.drain(..RESAMPLE_CHUNK).collect();
            match resampler.process(&[chunk], None) {
                Ok(mut channels) => {
                    if let Some(channel) = channels.pop() {
                        output.extend_from_slice(&channel);
                    }
                }
                Err(error) => {
                    eprintln!("resampler: {error}");
                    break;
                }
            }
        }
        output
    }

    /// Processes buffered samples padded with silence, so the end of a phrase is not lost.
    #[must_use]
    pub fn flush(&mut self) -> Vec<f32> {
        let Some(resampler) = self.inner.as_mut() else {
            return Vec::new();
        };
        if self.pending.is_empty() {
            return Vec::new();
        }
        let mut chunk = std::mem::take(&mut self.pending);
        chunk.resize(RESAMPLE_CHUNK, 0.0);
        match resampler.process(&[chunk], None) {
            Ok(mut channels) => channels.pop().unwrap_or_default(),
            Err(error) => {
                eprintln!("resampler: {error}");
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_16k_audio_through() -> Result<(), String> {
        let mut resampler = StreamResampler::new(16_000)?;
        let input = vec![0.5_f32; 640];
        assert_eq!(resampler.push(&input), input);
        Ok(())
    }

    #[test]
    fn resamples_48k_to_16k_without_losing_most_samples() -> Result<(), String> {
        let mut resampler = StreamResampler::new(48_000)?;
        let input: Vec<f32> = (0..48_000)
            .map(|index| (index as f32 * 0.01).sin() * 0.25)
            .collect();
        let mut output = Vec::new();
        for chunk in input.chunks(480) {
            output.extend(resampler.push(chunk));
        }
        output.extend(resampler.flush());

        let difference = (output.len() as i64 - 16_000).abs();
        assert!(difference <= 256, "got {} samples", output.len());
        Ok(())
    }
}
