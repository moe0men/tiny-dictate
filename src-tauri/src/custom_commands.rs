//! User-defined voice commands that run a local shell action.
//!
//! A command has one or more phrases separated by commas. Any of them must be
//! spoken at the beginning of a recording. The phrase is removed from the
//! transcript and the configured action is executed through `cmd /C` without a
//! console window.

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
    command
}

/// Splits the phrase field on commas. Empty pieces from extra commas are
/// ignored so a trailing comma does not create an empty trigger.
fn phrase_variants(phrase: &str) -> impl Iterator<Item = &str> {
    phrase
        .split(',')
        .map(str::trim)
        .filter(|variant| !variant.is_empty())
}

/// Case, punctuation, repeated spaces and ё/е do not affect the phrase key.
fn variant_key(variant: &str) -> String {
    phrase_tokens(variant).join(" ")
}

/// Validates commands that are about to be saved from the settings panel.
///
/// # Errors
///
/// Returns a message when a phrase or action is empty, a phrase has no letters
/// or digits, or two commands share a phrase. Repeated phrases inside one
/// command are saved once.
pub fn validate(commands: Vec<CustomCommand>) -> Result<Vec<CustomCommand>, String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(commands.len());
    for command in commands.into_iter().map(normalize_one) {
        if command.action.is_empty() {
            return Err("Укажите действие команды.".to_owned());
        }
        let mut kept = Vec::new();
        let mut local = HashSet::new();
        for variant in phrase_variants(&command.phrase) {
            let key = variant_key(variant);
            if key.is_empty() {
                return Err(format!("Во фразе «{variant}» должны быть буквы или цифры."));
            }
            if !local.insert(key.clone()) {
                continue;
            }
            if !seen.insert(key) {
                return Err(format!(
                    "Фраза «{variant}» уже используется другой командой."
                ));
            }
            kept.push(variant.to_owned());
        }
        if kept.is_empty() {
            return Err("Укажите хотя бы одну фразу команды: буквы или цифры.".to_owned());
        }
        let mut command = command;
        command.phrase = kept.join(", ");
        if command.title.is_empty() {
            command.title = kept[0].clone();
        }
        normalized.push(command);
    }
    Ok(normalized)
}

fn sanitize(commands: Vec<CustomCommand>) -> Vec<CustomCommand> {
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(commands.len());
    for command in commands.into_iter().map(normalize_one) {
        if command.action.is_empty() {
            eprintln!(
                "commands: ignoring invalid entry «{}»",
                command.title.trim()
            );
            continue;
        }
        let mut kept = Vec::new();
        let mut kept_keys = Vec::new();
        let mut local = HashSet::new();
        for variant in phrase_variants(&command.phrase) {
            let key = variant_key(variant);
            if key.is_empty() {
                eprintln!("commands: ignoring phrase without letters or digits «{variant}»");
                continue;
            }
            if seen.contains(&key) || !local.insert(key.clone()) {
                eprintln!("commands: ignoring duplicate phrase «{variant}»");
                continue;
            }
            kept.push(variant.to_owned());
            kept_keys.push(key);
        }
        if kept.is_empty() {
            eprintln!(
                "commands: ignoring entry «{}» without usable phrases",
                command.title.trim()
            );
            continue;
        }
        for key in kept_keys {
            seen.insert(key);
        }
        let mut command = command;
        command.phrase = kept.join(", ");
        if command.title.is_empty() {
            command.title = kept[0].clone();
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
        for variant in phrase_variants(&command.phrase) {
            let wanted = phrase_tokens(variant);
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
        // (for example a quoted executable path). `raw_arg` keeps the user's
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
        let commands = vec![command("Открой Firefox", "start firefox")];
        let fragments = [fragment("открой,"), fragment("FIREFOX!")];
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
        let commands = vec![command("открой firefox", "start firefox")];
        assert_eq!(
            detect(&[fragment("открой")], &commands),
            CommandState::Prefix
        );
        assert_eq!(
            detect(&[fragment("открой firefox")], &commands),
            CommandState::Matched(0)
        );
    }

    #[test]
    fn does_not_match_in_the_middle_of_speech() {
        let commands = vec![command("открой firefox", "start firefox")];
        let fragments = [fragment("пожалуйста открой firefox")];
        assert_eq!(detect(&fragments, &commands), CommandState::None);
    }

    #[test]
    fn ignores_disabled_commands() {
        let mut disabled = command("открой firefox", "start firefox");
        disabled.enabled = false;
        assert_eq!(
            detect(&[fragment("открой firefox")], &[disabled]),
            CommandState::None
        );
    }

    #[test]
    fn prefers_the_longest_matching_phrase() {
        let commands = vec![
            command("открой", "start short"),
            command("открой firefox", "start long"),
        ];
        assert_eq!(
            detect(&[fragment("открой firefox")], &commands),
            CommandState::Matched(1)
        );
        assert_eq!(
            detect(&[fragment("открой браузер")], &commands),
            CommandState::Matched(0)
        );
    }

    #[test]
    fn matches_any_phrase_from_a_comma_separated_list() {
        let commands = vec![command("открой браузер, запусти firefox", "start firefox")];
        assert_eq!(
            detect(&[fragment("открой браузер")], &commands),
            CommandState::Matched(0)
        );
        assert_eq!(
            detect(&[fragment("запусти,"), fragment("FIREFOX!")], &commands),
            CommandState::Matched(0)
        );
        assert_eq!(
            detect(&[fragment("запусти")], &commands),
            CommandState::Prefix
        );
        assert_eq!(
            detect(&[fragment("закрой браузер")], &commands),
            CommandState::None
        );
    }

    #[test]
    fn rejects_empty_fields_and_duplicate_phrases() {
        assert!(validate(vec![command("привет", "   ")]).is_err());
        assert!(validate(vec![command("!!!", "start x")]).is_err());
        let duplicate = vec![
            command("Открой Firefox", "start one"),
            command("открой   FIREFOX!", "start two"),
        ];
        assert!(validate(duplicate).is_err());
        assert!(validate(vec![command("открой браузер, !!!", "start x")]).is_err());
        let normalized = validate(vec![command(
            "  открой браузер ,, запусти Firefox, ОТКРОЙ   БРАУЗЕР!  ",
            " start firefox ",
        )])
        .unwrap();
        assert_eq!(normalized[0].phrase, "открой браузер, запусти Firefox");
        assert_eq!(normalized[0].title, "открой браузер");
        assert_eq!(normalized[0].action, "start firefox");
    }

    #[test]
    fn rejects_a_variant_shared_with_another_command() {
        let commands = vec![
            command("открой браузер, запусти firefox", "start one"),
            command("запусти   FIREFOX!", "start two"),
        ];
        assert!(validate(commands).is_err());
    }

    #[test]
    fn drops_duplicate_variants_when_loading_manual_edits() {
        let parsed: CommandsFile = serde_json::from_str(
            r#"{"commands":[
                {"title":"Браузер","phrase":"открой браузер, запусти firefox","action":"start firefox"},
                {"title":"","phrase":"запусти firefox, открой почту","action":"start mail"}
            ]}"#,
        )
        .expect("commands file parses");
        let sanitized = sanitize(parsed.commands);
        assert_eq!(sanitized.len(), 2);
        assert_eq!(sanitized[0].phrase, "открой браузер, запусти firefox");
        assert_eq!(sanitized[1].phrase, "открой почту");
        assert_eq!(sanitized[1].title, "открой почту");
    }

    #[test]
    fn round_trips_through_disk() -> Result<(), String> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-commands-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let commands = vec![CustomCommand {
            title: "Firefox".to_owned(),
            phrase: "открой браузер, запусти firefox".to_owned(),
            action: "start \"\" \"C:\\Program Files\\Mozilla Firefox\\firefox.exe\"".to_owned(),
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
        let parsed: CommandsFile = serde_json::from_str(
            r#"{"commands":[{"phrase":"открой firefox","action":"start firefox"}]}"#,
        )
        .expect("commands file parses");
        let sanitized = sanitize(parsed.commands);
        assert!(sanitized[0].enabled);
        assert_eq!(sanitized[0].title, "открой firefox");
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
