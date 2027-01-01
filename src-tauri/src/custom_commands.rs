//! User-defined voice commands that run a local shell action.
//!
//! A command is a phrase that must be spoken at the beginning of a recording.
//! The phrase is removed from the transcript and the configured action is
//! executed through `cmd /C` without a console window.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::text::Fragment;
use crate::translation::phrase_tokens;

const COMMANDS_FILE: &str = "custom_commands.json";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomCommand {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub phrase: String,
    #[serde(default)]
    pub action: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CommandsFile {
    #[serde(default)]
    commands: Vec<CustomCommand>,
}

/// What the live transcript currently means for the custom command table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandState {
    /// The transcript is not at the beginning of any enabled command.
    None,
    /// The transcript is a strict prefix of an enabled command; the output
    /// must wait until the full phrase is recognized or ruled out.
    Prefix,
    /// The beginning of the transcript is the phrase of this command.
    Matched(usize),
}

fn normalize_one(mut command: CustomCommand) -> CustomCommand {
    command.title = command.title.trim().to_owned();
    command.phrase = command.phrase.trim().to_owned();
    command.action = command.action.trim().to_owned();
    if command.title.is_empty() {
        command.title = command.phrase.clone();
    }
    command
}

/// Case, punctuation, repeated spaces and ё/е do not affect the phrase key.
#[must_use]
pub fn phrase_key(phrase: &str) -> String {
    phrase_tokens(phrase).join(" ")
}

/// Validates commands that are about to be saved from the settings panel.
///
/// # Errors
///
/// Returns a message when a phrase or action is empty or two commands use the
/// same phrase.
pub fn validate(commands: Vec<CustomCommand>) -> Result<Vec<CustomCommand>, String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(commands.len());
    for command in commands {
        let command = normalize_one(command);
        if phrase_tokens(&command.phrase).is_empty() {
            return Err("Укажите фразу команды: буквы или цифры.".to_owned());
        }
        if command.action.is_empty() {
            return Err("Укажите действие команды.".to_owned());
        }
        if !seen.insert(phrase_key(&command.phrase)) {
            return Err(format!(
                "Фраза «{}» уже используется другой командой.",
                command.phrase
            ));
        }
        normalized.push(command);
    }
    Ok(normalized)
}

fn sanitize(commands: Vec<CustomCommand>) -> Vec<CustomCommand> {
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(commands.len());
    for command in commands {
        let command = normalize_one(command);
        let key = phrase_key(&command.phrase);
        if key.is_empty() || command.action.is_empty() {
            eprintln!(
                "commands: ignoring invalid entry «{}»",
                command.title.trim()
            );
            continue;
        }
        if !seen.insert(key) {
            eprintln!("commands: ignoring duplicate phrase «{}»", command.phrase);
            continue;
        }
        result.push(command);
    }
    result
}

/// Loads commands from `custom_commands.json`; a missing or invalid file means
/// no commands. Invalid individual entries are skipped.
#[must_use]
pub fn load(config_dir: &Path) -> Vec<CustomCommand> {
    let path = config_dir.join(COMMANDS_FILE);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            eprintln!("commands: cannot read {}: {error}", path.display());
            return Vec::new();
        }
    };
    match serde_json::from_str::<CommandsFile>(&raw) {
        Ok(file) => sanitize(file.commands),
        Err(error) => {
            eprintln!("commands: ignoring invalid {}: {error}", path.display());
            Vec::new()
        }
    }
}

/// Writes commands atomically so a crash cannot leave a half-written file.
///
/// # Errors
///
/// Returns a message when the config directory cannot be created, the JSON
/// cannot be serialized, or the file cannot be replaced.
pub fn save(config_dir: &Path, commands: &[CustomCommand]) -> Result<(), String> {
    fs::create_dir_all(config_dir)
        .map_err(|error| format!("не удалось создать папку настроек: {error}"))?;
    let file = CommandsFile {
        commands: commands.to_vec(),
    };
    let json = serde_json::to_string_pretty(&file)
        .map_err(|error| format!("не удалось сохранить команды: {error}"))?;
    let tmp = config_dir.join("custom_commands.json.tmp");
    fs::write(&tmp, json).map_err(|error| format!("не удалось записать команды: {error}"))?;
    fs::rename(&tmp, config_dir.join(COMMANDS_FILE))
        .map_err(|error| format!("не удалось заменить файл команд: {error}"))
}

/// Finds the longest enabled command at the beginning of the live transcript.
/// A transcript made only of the first words of a command is reported as
/// `Prefix` so the caller can postpone typing until the phrase completes.
#[must_use]
pub fn detect<'a>(
    fragments: impl IntoIterator<Item = &'a Fragment>,
    commands: &[CustomCommand],
) -> CommandState {
    let mut tokens = Vec::new();
    for fragment in fragments {
        tokens.extend(phrase_tokens(&fragment.text));
    }
    if tokens.is_empty() {
        return CommandState::None;
    }

    let mut prefix = false;
    let mut best: Option<(usize, usize)> = None;
    for (index, command) in commands.iter().enumerate() {
        if !command.enabled {
            continue;
        }
        let wanted = phrase_tokens(&command.phrase);
        if wanted.is_empty() {
            continue;
        }
        if tokens.len() >= wanted.len() {
            if tokens[..wanted.len()] == wanted[..]
                && best.is_none_or(|(length, _)| wanted.len() > length)
            {
                best = Some((wanted.len(), index));
            }
        } else if wanted[..tokens.len()] == tokens[..] {
            prefix = true;
        }
    }

    if let Some((_, index)) = best {
        CommandState::Matched(index)
    } else if prefix {
        CommandState::Prefix
    } else {
        CommandState::None
    }
}

/// Executes the configured action through `cmd /C` without a console window.
///
/// # Errors
///
/// Returns a message when the shell process cannot be spawned.
pub fn run_action(action: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    Command::new("cmd")
        // `arg` would CRT-quote embedded quotes and break `cmd` syntax
        // (for example `start "" "steam://..."`). `raw_arg` keeps the user's
        // command line intact; no `/S`, so a quoted executable path also works.
        .raw_arg(format!("/D /C {action}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("не удалось запустить cmd: {error}"))
}

/// Snapshot of the commands that are enabled for the next recording.
#[must_use]
pub fn enabled(commands: &[CustomCommand]) -> Vec<CustomCommand> {
    commands
        .iter()
        .filter(|command| command.enabled)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(text: &str) -> Fragment {
        Fragment {
            text: text.to_owned(),
            join: false,
            start: 0.0,
            end: 0.0,
        }
    }

    fn command(phrase: &str, action: &str) -> CustomCommand {
        CustomCommand {
            title: String::new(),
            phrase: phrase.to_owned(),
            action: action.to_owned(),
            enabled: true,
        }
    }

    #[test]
    fn matches_a_command_at_the_beginning_ignoring_case_and_punctuation() {
        let commands = vec![command("Запусти апекс", "start s")];
        let fragments = [fragment("запусти,"), fragment("АПЕКС!")];
        assert_eq!(detect(&fragments, &commands), CommandState::Matched(0));
    }

    #[test]
    fn handles_yo_and_repeated_spaces() {
        let commands = vec![command("включи ёлку", "start y")];
        let fragments = [fragment("Включи   елку")];
        assert_eq!(detect(&fragments, &commands), CommandState::Matched(0));
    }

    #[test]
    fn reports_a_prefix_until_the_phrase_is_complete() {
        let commands = vec![command("запусти апекс", "start s")];
        assert_eq!(
            detect(&[fragment("запусти")], &commands),
            CommandState::Prefix
        );
        assert_eq!(
            detect(&[fragment("запусти апекс")], &commands),
            CommandState::Matched(0)
        );
    }

    #[test]
    fn does_not_match_in_the_middle_of_speech() {
        let commands = vec![command("запусти апекс", "start s")];
        let fragments = [fragment("пожалуйста запусти апекс")];
        assert_eq!(detect(&fragments, &commands), CommandState::None);
    }

    #[test]
    fn ignores_disabled_commands() {
        let mut disabled = command("запусти апекс", "start s");
        disabled.enabled = false;
        assert_eq!(
            detect(&[fragment("запусти апекс")], &[disabled]),
            CommandState::None
        );
    }

    #[test]
    fn prefers_the_longest_matching_phrase() {
        let commands = vec![
            command("запусти", "start short"),
            command("запусти апекс", "start long"),
        ];
        assert_eq!(
            detect(&[fragment("запусти апекс")], &commands),
            CommandState::Matched(1)
        );
        assert_eq!(
            detect(&[fragment("запусти игру")], &commands),
            CommandState::Matched(0)
        );
    }

    #[test]
    fn rejects_empty_fields_and_duplicate_phrases() {
        assert!(validate(vec![command("привет", "   ")]).is_err());
        assert!(validate(vec![command("!!!", "start x")]).is_err());
        let duplicate = vec![
            command("Запусти апекс", "start one"),
            command("запусти, АПЕКС!", "start two"),
        ];
        assert!(validate(duplicate).is_err());
        let normalized = validate(vec![command("  запусти апекс ", " start s ")]).unwrap();
        assert_eq!(normalized[0].title, "запусти апекс");
        assert_eq!(normalized[0].action, "start s");
    }

    #[test]
    fn round_trips_through_disk() -> Result<(), String> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-commands-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let commands = vec![CustomCommand {
            title: "Apex".to_owned(),
            phrase: "запусти апекс".to_owned(),
            action: "start \"\" \"steam://rungameid/1172470\"".to_owned(),
            enabled: true,
        }];
        save(&dir, &commands)?;
        assert_eq!(load(&dir), commands);

        let _ = fs::remove_dir_all(&dir);
        assert!(load(&dir).is_empty());
        Ok(())
    }

    #[test]
    fn old_entries_without_enabled_default_to_on() {
        let parsed: CommandsFile =
            serde_json::from_str(r#"{"commands":[{"phrase":"запусти апекс","action":"start s"}]}"#)
                .expect("commands file parses");
        let sanitized = sanitize(parsed.commands);
        assert!(sanitized[0].enabled);
        assert_eq!(sanitized[0].title, "запусти апекс");
    }

    #[test]
    fn runs_an_action_through_cmd() -> Result<(), String> {
        use std::thread;
        use std::time::{Duration, Instant};

        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-action-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let marker = dir.join("marker.txt");
        let _ = fs::remove_file(&marker);

        run_action(&format!("echo ok> \"{}\"", marker.display()))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let content = fs::read_to_string(&marker).map_err(|error| error.to_string())?;
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(content.trim(), "ok");
        Ok(())
    }
}
