//! Persistent application settings.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::hotkey::{DEFAULT_HOTKEY, HotkeySpec};

const SETTINGS_FILE: &str = "settings.json";
const MIN_SILENCE_SECS: u64 = 5;
const MAX_SILENCE_SECS: u64 = 10;
const MAX_GLASS_TRANSPARENCY: u8 = 80;
const DEFAULT_GLASS_TRANSPARENCY: u8 = 45;
pub const DEFAULT_TRANSLATE_TO_ENGLISH_PHRASE: &str = "перевести на английский";
pub const DEFAULT_TRANSLATE_TO_RUSSIAN_PHRASE: &str = "перевести на русский";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverlayMode {
    Indicator,
    #[default]
    Captions,
    Both,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hotkey: String,
    pub microphone: Option<String>,
    pub overlay: OverlayMode,
    pub corner: Corner,
    pub silence_timeout_secs: u64,
    /// How much of the desktop shows through the text panel, in percent.
    /// Zero is a dense tint; the maximum keeps the text readable on a
    /// system without the Acrylic fallback.
    pub glass_transparency: u8,
    /// Translation is opt-in. When off, the trigger phrases are ignored and no
    /// translation pass or model loading happens.
    pub translation_enabled: bool,
    pub translate_to_english_phrase: String,
    pub translate_to_russian_phrase: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_HOTKEY.to_owned(),
            microphone: None,
            overlay: OverlayMode::default(),
            corner: Corner::default(),
            silence_timeout_secs: 5,
            glass_transparency: DEFAULT_GLASS_TRANSPARENCY,
            translation_enabled: false,
            translate_to_english_phrase: DEFAULT_TRANSLATE_TO_ENGLISH_PHRASE.to_owned(),
            translate_to_russian_phrase: DEFAULT_TRANSLATE_TO_RUSSIAN_PHRASE.to_owned(),
        }
    }
}

impl Settings {
    /// Keeps values from the UI and from disk inside the supported ranges.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.hotkey = match HotkeySpec::parse(&self.hotkey) {
            Ok(spec) => spec.display(),
            Err(_) => DEFAULT_HOTKEY.to_owned(),
        };
        self.microphone = self
            .microphone
            .take()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        self.silence_timeout_secs = self
            .silence_timeout_secs
            .clamp(MIN_SILENCE_SECS, MAX_SILENCE_SECS);
        self.glass_transparency = self.glass_transparency.min(MAX_GLASS_TRANSPARENCY);
        self.translate_to_english_phrase = crate::translation::sanitize_phrase(
            &self.translate_to_english_phrase,
            DEFAULT_TRANSLATE_TO_ENGLISH_PHRASE,
        );
        self.translate_to_russian_phrase = crate::translation::sanitize_phrase(
            &self.translate_to_russian_phrase,
            DEFAULT_TRANSLATE_TO_RUSSIAN_PHRASE,
        );
        if crate::translation::phrases_equivalent(
            &self.translate_to_english_phrase,
            &self.translate_to_russian_phrase,
        ) {
            self.translate_to_english_phrase = DEFAULT_TRANSLATE_TO_ENGLISH_PHRASE.to_owned();
            self.translate_to_russian_phrase = DEFAULT_TRANSLATE_TO_RUSSIAN_PHRASE.to_owned();
        }
        self
    }

    /// Loads settings, falling back to defaults when the file is missing or invalid.
    #[must_use]
    pub fn load(config_dir: &Path) -> Self {
        let path = config_dir.join(SETTINGS_FILE);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                eprintln!("settings: cannot read {}: {error}", path.display());
                return Self::default();
            }
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(settings) => settings.normalized(),
            Err(error) => {
                eprintln!("settings: ignoring invalid {}: {error}", path.display());
                Self::default()
            }
        }
    }

    /// Writes the settings atomically so a crash cannot leave a half-written file.
    ///
    /// # Errors
    ///
    /// Returns a message when the config directory cannot be created, the JSON cannot be
    /// serialized, or the file cannot be replaced.
    pub fn save(&self, config_dir: &Path) -> Result<(), String> {
        fs::create_dir_all(config_dir)
            .map_err(|error| format!("не удалось создать папку настроек: {error}"))?;
        let json = serde_json::to_string_pretty(&self.clone().normalized())
            .map_err(|error| format!("не удалось сохранить настройки: {error}"))?;
        let tmp = config_dir.join("settings.json.tmp");
        fs::write(&tmp, json).map_err(|error| format!("не удалось записать настройки: {error}"))?;
        fs::rename(&tmp, config_dir.join(SETTINGS_FILE))
            .map_err(|error| format!("не удалось заменить файл настроек: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixes_invalid_hotkey_and_timeout() {
        let settings = Settings {
            hotkey: "Shift+A".to_owned(),
            microphone: Some("   ".to_owned()),
            overlay: OverlayMode::Captions,
            corner: Corner::BottomLeft,
            silence_timeout_secs: 42,
            glass_transparency: 200,
            translation_enabled: true,
            translate_to_english_phrase: " translate   to English! ".to_owned(),
            translate_to_russian_phrase: "translate to russian".to_owned(),
        }
        .normalized();

        assert_eq!(settings.hotkey, DEFAULT_HOTKEY);
        assert_eq!(settings.microphone, None);
        assert_eq!(settings.overlay, OverlayMode::Captions);
        assert_eq!(settings.corner, Corner::BottomLeft);
        assert_eq!(settings.silence_timeout_secs, 10);
        assert_eq!(settings.glass_transparency, MAX_GLASS_TRANSPARENCY);
        assert!(settings.translation_enabled);
        assert_eq!(
            settings.translate_to_english_phrase,
            "translate to English!"
        );
        assert_eq!(settings.translate_to_russian_phrase, "translate to russian");
    }

    #[test]
    fn canonicalizes_a_valid_hotkey() {
        let settings = Settings {
            hotkey: "shift + ctrl + f4".to_owned(),
            ..Settings::default()
        }
        .normalized();
        assert_eq!(settings.hotkey, "Ctrl+Shift+F4");
    }

    #[test]
    fn defaults_are_sane() {
        let settings = Settings::default();
        assert_eq!(settings.hotkey, DEFAULT_HOTKEY);
        assert_eq!(settings.microphone, None);
        assert_eq!(settings.overlay, OverlayMode::Captions);
        assert_eq!(settings.corner, Corner::BottomRight);
        assert_eq!(settings.silence_timeout_secs, 5);
        assert_eq!(settings.glass_transparency, DEFAULT_GLASS_TRANSPARENCY);
        assert!(!settings.translation_enabled);
        assert_eq!(
            settings.translate_to_english_phrase,
            DEFAULT_TRANSLATE_TO_ENGLISH_PHRASE
        );
        assert_eq!(
            settings.translate_to_russian_phrase,
            DEFAULT_TRANSLATE_TO_RUSSIAN_PHRASE
        );
    }

    #[test]
    fn ignores_the_removed_language_field() {
        let settings: Settings = serde_json::from_str(r#"{"language":"en","overlay":"captions"}"#)
            .expect("old settings file parses");
        let settings = settings.normalized();
        assert_eq!(settings.hotkey, DEFAULT_HOTKEY);
        assert_eq!(settings.overlay, OverlayMode::Captions);
        assert!(!settings.translation_enabled);
        assert_eq!(
            settings.translate_to_english_phrase,
            DEFAULT_TRANSLATE_TO_ENGLISH_PHRASE
        );
        assert_eq!(
            settings.translate_to_russian_phrase,
            DEFAULT_TRANSLATE_TO_RUSSIAN_PHRASE
        );
    }

    #[test]
    fn round_trips_through_disk() -> Result<(), String> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let settings = Settings {
            hotkey: "Alt+F9".to_owned(),
            microphone: Some("USB microphone".to_owned()),
            overlay: OverlayMode::Indicator,
            corner: Corner::BottomRight,
            silence_timeout_secs: 9,
            glass_transparency: 60,
            translation_enabled: true,
            translate_to_english_phrase: "say in English".to_owned(),
            translate_to_russian_phrase: "say in Russian".to_owned(),
        };

        settings.save(&dir)?;
        assert_eq!(Settings::load(&dir), settings);
        let updated = Settings {
            silence_timeout_secs: 5,
            ..settings
        };
        updated.save(&dir)?;
        assert_eq!(Settings::load(&dir), updated);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
