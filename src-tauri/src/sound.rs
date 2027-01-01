//! Built-in and user-provided WAV feedback sounds.
//!
//! Sounds are optional. Built-in files ship as Tauri resources under `sounds/`;
//! custom files live in `<config_dir>/sounds/` so they survive updates and stay
//! with the portable `data` folder. Playback is queued on a dedicated thread so
//! short events such as stop followed by done do not cut each other off.

use std::fs;
use std::io::ErrorKind;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use std::thread;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use windows::Win32::Media::Audio::{PlaySoundW, SND_FILENAME, SND_NODEFAULT};
use windows::core::PCWSTR;

use crate::settings::SoundPreset;
use crate::state::{AppShared, lock};

const SOUNDS_DIR: &str = "sounds";
const MAX_SOUND_BYTES: usize = 2 * 1024 * 1024;

static PLAYER: OnceLock<mpsc::Sender<PathBuf>> = OnceLock::new();

/// A moment in dictation that can play a sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundSlot {
    Listen,
    Stop,
    Done,
}

impl SoundSlot {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "listen" => Some(Self::Listen),
            "stop" => Some(Self::Stop),
            "done" => Some(Self::Done),
            _ => None,
        }
    }
}

/// Which custom slots currently have a file in the app data folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CustomSounds {
    pub listen: bool,
    pub stop: bool,
    pub done: bool,
}

pub fn custom_sounds(config_dir: &Path) -> CustomSounds {
    CustomSounds {
        listen: custom_path(config_dir, SoundSlot::Listen).is_file(),
        stop: custom_path(config_dir, SoundSlot::Stop).is_file(),
        done: custom_path(config_dir, SoundSlot::Done).is_file(),
    }
}

fn builtin_name(preset: SoundPreset, slot: SoundSlot) -> &'static str {
    match (preset, slot) {
        (SoundPreset::First, SoundSlot::Listen) => "01_listen.wav",
        (SoundPreset::First, SoundSlot::Stop) => "01_stop.wav",
        (SoundPreset::First, SoundSlot::Done) => "01_done.wav",
        (SoundPreset::Second, SoundSlot::Listen) => "02_listen.wav",
        (SoundPreset::Second, SoundSlot::Stop) => "02_stop.wav",
        (SoundPreset::Second, SoundSlot::Done) => "02_done.wav",
    }
}

fn custom_filename(slot: SoundSlot) -> &'static str {
    match slot {
        SoundSlot::Listen => "custom_listen.wav",
        SoundSlot::Stop => "custom_stop.wav",
        SoundSlot::Done => "custom_done.wav",
    }
}

fn custom_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(SOUNDS_DIR)
}

fn custom_path(config_dir: &Path, slot: SoundSlot) -> PathBuf {
    custom_dir(config_dir).join(custom_filename(slot))
}

fn resolve_from(
    config_dir: &Path,
    builtin_dir: Option<&Path>,
    preset: SoundPreset,
    slot: SoundSlot,
) -> Option<PathBuf> {
    let custom = custom_path(config_dir, slot);
    if custom.is_file() {
        return Some(custom);
    }
    let builtin = builtin_dir?.join(builtin_name(preset, slot));
    builtin.is_file().then_some(builtin)
}

fn builtin_dir(app: &AppHandle) -> Option<PathBuf> {
    let probe = builtin_name(SoundPreset::First, SoundSlot::Listen);
    if let Ok(dir) = app
        .path()
        .resolve(SOUNDS_DIR, tauri::path::BaseDirectory::Resource)
        && dir.join(probe).is_file()
    {
        return Some(dir);
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join(SOUNDS_DIR);
    dev.join(probe).is_file().then_some(dev)
}

fn resolve_sound(shared: &AppShared, preset: SoundPreset, slot: SoundSlot) -> Option<PathBuf> {
    resolve_from(
        &shared.config_dir,
        builtin_dir(&shared.app).as_deref(),
        preset,
        slot,
    )
}

fn player() -> Option<&'static mpsc::Sender<PathBuf>> {
    Some(PLAYER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<PathBuf>();
        if let Err(error) = thread::Builder::new()
            .name("tiny-dictate-sound".to_owned())
            .spawn(move || {
                while let Ok(path) = receiver.recv() {
                    if let Err(error) = play_blocking(&path) {
                        eprintln!("sound: {error}");
                    }
                }
            })
        {
            eprintln!("sound: cannot start player: {error}");
        }
        sender
    }))
}

fn play_blocking(path: &Path) -> Result<(), String> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a valid null-terminated UTF-16 buffer that lives until
    // `PlaySoundW` returns. The call only reads it.
    let played = unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_FILENAME | SND_NODEFAULT) };
    if played.as_bool() {
        Ok(())
    } else {
        Err(format!(
            "Windows не смог воспроизвести звук {}",
            path.display()
        ))
    }
}

fn enqueue(path: PathBuf) -> Result<(), String> {
    let sender = player().ok_or_else(|| "звуковой поток недоступен".to_owned())?;
    sender
        .send(path)
        .map_err(|_| "звуковой поток недоступен".to_owned())
}

/// Plays a feedback sound if sounds are enabled in settings.
pub fn play_event(shared: &AppShared, slot: SoundSlot) {
    let settings = lock(&shared.settings).clone();
    if !settings.sounds_enabled {
        return;
    }
    let Some(path) = resolve_sound(shared, settings.sound_preset, slot) else {
        eprintln!("sound: built-in file for {slot:?} not found");
        return;
    };
    if let Err(error) = enqueue(path) {
        eprintln!("sound: {error}");
    }
}

/// Plays the sound that is currently assigned to a slot, even when feedback
/// sounds are disabled. Used by the preview buttons in settings.
pub fn preview(shared: &AppShared, slot: SoundSlot) -> Result<(), String> {
    let preset = lock(&shared.settings).sound_preset;
    let path = resolve_sound(shared, preset, slot)
        .ok_or_else(|| "не удалось найти файл звука".to_owned())?;
    enqueue(path)
}

fn validate_wav(file_name: &str, bytes: &[u8]) -> Result<(), String> {
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".wav") && !lower.ends_with(".wave") {
        return Err("Выберите файл WAV.".to_owned());
    }
    if bytes.len() > MAX_SOUND_BYTES {
        return Err("Файл звука больше 2 МБ.".to_owned());
    }
    let has_chunk = |name: &[u8; 4]| bytes.windows(4).any(|window| window == name);
    if bytes.len() < 44
        || &bytes[0..4] != b"RIFF"
        || &bytes[8..12] != b"WAVE"
        || !has_chunk(b"fmt ")
        || !has_chunk(b"data")
    {
        return Err("Файл повреждён или не является WAV.".to_owned());
    }
    Ok(())
}

/// Copies a user-selected WAV into the app data folder for a slot.
///
/// # Errors
///
/// Returns a message when the file is not a valid WAV, is larger than 2 MB,
/// or cannot be written to `<config_dir>/sounds`.
pub fn import_custom(
    config_dir: &Path,
    slot: SoundSlot,
    file_name: &str,
    bytes: &[u8],
) -> Result<CustomSounds, String> {
    validate_wav(file_name, bytes)?;
    let dir = custom_dir(config_dir);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("не удалось создать папку звуков: {error}"))?;
    let name = custom_filename(slot);
    let tmp = dir.join(format!("{name}.tmp"));
    fs::write(&tmp, bytes).map_err(|error| format!("не удалось записать звук: {error}"))?;
    fs::rename(&tmp, dir.join(name))
        .map_err(|error| format!("не удалось заменить звук: {error}"))?;
    Ok(custom_sounds(config_dir))
}

/// Removes a custom sound so the selected built-in preset is used again.
///
/// # Errors
///
/// Returns a message when an existing custom file cannot be removed.
pub fn reset_custom(config_dir: &Path, slot: SoundSlot) -> Result<CustomSounds, String> {
    let path = custom_path(config_dir, slot);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(format!("не удалось удалить свой звук: {error}")),
    }
    let _ = fs::remove_file(custom_dir(config_dir).join(format!("{}.tmp", custom_filename(slot))));
    Ok(custom_sounds(config_dir))
}

pub fn parse_slot(value: &str) -> Result<SoundSlot, String> {
    SoundSlot::parse(value).ok_or_else(|| "неизвестный звук".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("sound-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    fn tiny_wav() -> Vec<u8> {
        let mut bytes = vec![0_u8; 44];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[8..12].copy_from_slice(b"WAVE");
        bytes[12..16].copy_from_slice(b"fmt ");
        bytes[36..40].copy_from_slice(b"data");
        bytes
    }

    #[test]
    fn accepts_only_wav_files() {
        assert!(validate_wav("click.wav", &tiny_wav()).is_ok());
        assert!(validate_wav("click.WAVE", &tiny_wav()).is_ok());
        assert!(validate_wav("click.mp3", &tiny_wav()).is_err());
        assert!(validate_wav("empty.wav", &[]).is_err());
        let mut broken = tiny_wav();
        broken[0..4].copy_from_slice(b"OggS");
        assert!(validate_wav("broken.wav", &broken).is_err());
        let too_big = vec![0_u8; MAX_SOUND_BYTES + 1];
        assert!(validate_wav("big.wav", &too_big).is_err());
    }

    #[test]
    fn custom_files_override_the_selected_preset_and_reset_restores_it() -> Result<(), String> {
        let root = temp_dir("override");
        let config_dir = root.join("config");
        let builtin_dir = root.join("builtin");
        fs::create_dir_all(&builtin_dir).map_err(|error| error.to_string())?;
        for preset in [SoundPreset::First, SoundPreset::Second] {
            for slot in [SoundSlot::Listen, SoundSlot::Stop, SoundSlot::Done] {
                fs::write(builtin_dir.join(builtin_name(preset, slot)), b"wav")
                    .map_err(|error| error.to_string())?;
            }
        }

        let first = SoundPreset::First;
        let second = SoundPreset::Second;
        assert_eq!(
            resolve_from(&config_dir, Some(&builtin_dir), first, SoundSlot::Listen),
            Some(builtin_dir.join("01_listen.wav"))
        );
        assert_eq!(
            resolve_from(&config_dir, Some(&builtin_dir), second, SoundSlot::Stop),
            Some(builtin_dir.join("02_stop.wav"))
        );

        let imported = import_custom(&config_dir, SoundSlot::Listen, "my sound.wav", &tiny_wav())?;
        assert_eq!(
            imported,
            CustomSounds {
                listen: true,
                stop: false,
                done: false,
            }
        );
        let custom = custom_path(&config_dir, SoundSlot::Listen);
        assert_eq!(
            fs::read(&custom).map_err(|error| error.to_string())?,
            tiny_wav()
        );
        assert_eq!(
            resolve_from(&config_dir, Some(&builtin_dir), second, SoundSlot::Listen),
            Some(custom)
        );

        let reset = reset_custom(&config_dir, SoundSlot::Listen)?;
        assert_eq!(reset, CustomSounds::default());
        assert_eq!(
            resolve_from(&config_dir, Some(&builtin_dir), first, SoundSlot::Listen),
            Some(builtin_dir.join("01_listen.wav"))
        );
        assert_eq!(
            resolve_from(&config_dir, Some(&builtin_dir), second, SoundSlot::Done),
            Some(builtin_dir.join("02_done.wav"))
        );
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn custom_slots_are_independent() -> Result<(), String> {
        let root = temp_dir("slots");
        let config_dir = root.join("config");
        import_custom(&config_dir, SoundSlot::Stop, "stop.wav", &tiny_wav())?;
        assert_eq!(
            custom_sounds(&config_dir),
            CustomSounds {
                listen: false,
                stop: true,
                done: false,
            }
        );
        reset_custom(&config_dir, SoundSlot::Done)?;
        assert!(custom_sounds(&config_dir).stop);
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
