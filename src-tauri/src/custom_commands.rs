//! User-defined voice commands that run a local shell action.
//!
//! A command has one or more phrases separated by commas. Any of them must be
//! spoken at the beginning of a recording. The phrase is removed from the
//! transcript and the configured action is executed either through `cmd /C` or
//! like a command typed into the Windows Run dialog (`ShellExecuteW`).

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::text::Fragment;
use crate::translation::phrase_tokens;

const COMMANDS_FILE: &str = "custom_commands.json";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn default_enabled() -> bool {
    true
}

fn new_command_id() -> String {
    format!(
        "cmd-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}

fn ensure_unique_id(id: &mut String, seen: &mut HashSet<String>) {
    if id.is_empty() || seen.contains(id) {
        loop {
            let candidate = new_command_id();
            if !seen.contains(&candidate) {
                *id = candidate;
                break;
            }
        }
    }
    seen.insert(id.clone());
}

/// How the configured action is started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchMode {
    /// A command line for `cmd /D /C`, without a console window.
    #[default]
    Cmd,
    /// Like Win+R: hands the whole string to the Windows shell, which resolves
    /// URI protocols such as `quattro://connect`.
    WinR,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomCommand {
    /// Stable identifier for the in-memory toggle state. Assigned when a
    /// command is created or loaded without one.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub phrase: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub mode: LaunchMode,
    /// When set, the command alternates between `action` and `action2` on
    /// successive triggers. The state lives in memory until the app exits.
    #[serde(default)]
    pub toggle: bool,
    #[serde(default)]
    pub action2: String,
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
    command.id = command.id.trim().to_owned();
    command.title = command.title.trim().to_owned();
    command.phrase = command.phrase.trim().to_owned();
    command.action = command.action.trim().to_owned();
    command.action2 = command.action2.trim().to_owned();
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
/// Returns a message when a phrase or action is empty or a phrase has no
/// letters or digits, or when a toggling command has no second action.
/// Repeated phrases inside one command are saved once. Separate commands may
/// share a phrase; the first enabled command wins.
pub fn validate(commands: Vec<CustomCommand>) -> Result<Vec<CustomCommand>, String> {
    let mut normalized = Vec::with_capacity(commands.len());
    let mut seen_ids = HashSet::new();
    for command in commands.into_iter().map(normalize_one) {
        if command.action.is_empty() {
            return Err("Укажите действие команды.".to_owned());
        }
        if command.toggle && command.action2.is_empty() {
            return Err("Укажите второе действие для режима «Переключатель».".to_owned());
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
            kept.push(variant.to_owned());
        }
        if kept.is_empty() {
            return Err("Укажите хотя бы одну фразу команды: буквы или цифры.".to_owned());
        }
        let mut command = command;
        ensure_unique_id(&mut command.id, &mut seen_ids);
        if !command.toggle {
            command.action2.clear();
        }
        command.phrase = kept.join(", ");
        if command.title.is_empty() {
            command.title = kept[0].clone();
        }
        normalized.push(command);
    }
    Ok(normalized)
}

fn sanitize(commands: Vec<CustomCommand>) -> Vec<CustomCommand> {
    let mut result = Vec::with_capacity(commands.len());
    let mut seen_ids = HashSet::new();
    for command in commands.into_iter().map(normalize_one) {
        if command.action.is_empty() {
            eprintln!(
                "commands: ignoring invalid entry «{}»",
                command.title.trim()
            );
            continue;
        }
        let mut kept = Vec::new();
        let mut local = HashSet::new();
        for variant in phrase_variants(&command.phrase) {
            let key = variant_key(variant);
            if key.is_empty() {
                eprintln!("commands: ignoring phrase without letters or digits «{variant}»");
                continue;
            }
            if !local.insert(key) {
                eprintln!("commands: ignoring duplicate phrase «{variant}»");
                continue;
            }
            kept.push(variant.to_owned());
        }
        if kept.is_empty() {
            eprintln!(
                "commands: ignoring entry «{}» without usable phrases",
                command.title.trim()
            );
            continue;
        }
        let mut command = command;
        ensure_unique_id(&mut command.id, &mut seen_ids);
        if !command.toggle {
            command.action2.clear();
        } else if command.action2.is_empty() {
            eprintln!(
                "commands: ignoring toggle mode without a second action «{}»",
                command.title.trim()
            );
            command.toggle = false;
        }
        command.phrase = kept.join(", ");
        if command.title.is_empty() {
            command.title = kept[0].clone();
        }
        result.push(command);
    }
    result
}

/// In-memory flip state for toggling commands. It is intentionally not saved
/// to disk: after restarting the app the first action runs again.
#[derive(Debug, Default)]
pub struct ToggleStates {
    flipped: HashSet<String>,
}

impl ToggleStates {
    /// Returns the action for the next trigger and whether it is the second
    /// one. Normal commands always use their single action.
    #[must_use]
    pub fn next_action<'a>(&self, command: &'a CustomCommand) -> (&'a str, bool) {
        if command.toggle && self.flipped.contains(&command.id) {
            (&command.action2, true)
        } else {
            (&command.action, false)
        }
    }

    /// Records a successful launch: after the first action the next trigger
    /// runs the second one, and after the second it returns to the first.
    pub fn record(&mut self, command: &CustomCommand, second: bool) {
        if !command.toggle || command.id.is_empty() {
            return;
        }
        if second {
            self.flipped.remove(&command.id);
        } else {
            self.flipped.insert(command.id.clone());
        }
    }

    /// Drops state for removed commands and resets it when a command's
    /// behavior changed. Renaming or enabling/disabling keeps the state.
    pub fn retain_matching(&mut self, old: &[CustomCommand], new: &[CustomCommand]) {
        self.flipped.retain(|id| {
            let Some(previous) = old.iter().find(|command| command.id == *id) else {
                return false;
            };
            let Some(current) = new.iter().find(|command| command.id == *id) else {
                return false;
            };
            previous.toggle
                && current.toggle
                && previous.phrase == current.phrase
                && previous.action == current.action
                && previous.action2 == current.action2
                && previous.mode == current.mode
        });
    }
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

/// Pre-tokenized command phrases for the live recording loop. Building this
/// once per recording avoids splitting and normalizing every configured phrase
/// on each ASR event.
#[derive(Clone, Debug, Default)]
pub struct CommandMatcher {
    rules: Vec<PreparedRule>,
}

#[derive(Clone, Debug)]
struct PreparedRule {
    command_index: usize,
    phrases: Vec<Vec<String>>,
}

impl CommandMatcher {
    #[must_use]
    pub fn new(commands: &[CustomCommand]) -> Self {
        let rules = commands
            .iter()
            .enumerate()
            .filter(|(_, command)| command.enabled)
            .filter_map(|(command_index, command)| {
                let phrases: Vec<Vec<String>> = phrase_variants(&command.phrase)
                    .map(phrase_tokens)
                    .filter(|tokens| !tokens.is_empty())
                    .collect();
                (!phrases.is_empty()).then_some(PreparedRule {
                    command_index,
                    phrases,
                })
            })
            .collect();
        Self { rules }
    }

    /// Finds the longest enabled command at the beginning of the live
    /// transcript. A transcript made only of the first words of a command is
    /// reported as `Prefix` so the caller can postpone typing until the phrase
    /// completes. If two commands share a phrase, the earlier one wins.
    #[must_use]
    pub fn detect<'a>(&self, fragments: impl IntoIterator<Item = &'a Fragment>) -> CommandState {
        if self.rules.is_empty() {
            return CommandState::None;
        }
        let mut tokens = Vec::new();
        for fragment in fragments {
            tokens.extend(phrase_tokens(&fragment.text));
        }
        if tokens.is_empty() {
            return CommandState::None;
        }

        let mut prefix = false;
        let mut best: Option<(usize, usize)> = None;
        for rule in &self.rules {
            for wanted in &rule.phrases {
                if tokens.len() >= wanted.len() {
                    if tokens[..wanted.len()] == wanted[..]
                        && best.is_none_or(|(length, _)| wanted.len() > length)
                    {
                        best = Some((wanted.len(), rule.command_index));
                    }
                } else if wanted[..tokens.len()] == tokens[..] {
                    prefix = true;
                }
            }
        }

        if let Some((_, command_index)) = best {
            CommandState::Matched(command_index)
        } else if prefix {
            CommandState::Prefix
        } else {
            CommandState::None
        }
    }
}

/// Convenience wrapper for tests and one-off checks. The recording loop holds
/// a [`CommandMatcher`] instead.
#[cfg(test)]
#[must_use]
pub fn detect<'a>(
    fragments: impl IntoIterator<Item = &'a Fragment>,
    commands: &[CustomCommand],
) -> CommandState {
    CommandMatcher::new(commands).detect(fragments)
}

/// Executes the configured action through `cmd /D /C` or through the Windows
/// shell (`Win+R` behavior), without a console window.
///
/// # Errors
///
/// Returns a message when the shell process cannot be spawned or Windows
/// reports that the Win+R command could not be started.
pub fn run_action(action: &str, mode: LaunchMode) -> Result<(), String> {
    match mode {
        LaunchMode::Cmd => run_cmd_action(action),
        LaunchMode::WinR => run_winr_action(action),
    }
}

fn run_cmd_action(action: &str) -> Result<(), String> {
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

fn run_winr_action(action: &str) -> Result<(), String> {
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let operation = wide("open");
    let file = wide(action);
    // SAFETY: both buffers are valid, null-terminated UTF-16 strings that live
    // until the call returns. `ShellExecuteW` only reads them.
    let result = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::PCWSTR(operation.as_ptr()),
            windows::core::PCWSTR(file.as_ptr()),
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!(
            "Windows не смог выполнить действие через Win+R (код {code})"
        ));
    }
    Ok(())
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
            id: String::new(),
            title: String::new(),
            phrase: phrase.to_owned(),
            action: action.to_owned(),
            mode: LaunchMode::Cmd,
            toggle: false,
            action2: String::new(),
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
    fn rejects_empty_fields_and_dedupes_phrases_inside_a_command() {
        assert!(validate(vec![command("привет", "   ")]).is_err());
        assert!(validate(vec![command("!!!", "start x")]).is_err());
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
    fn shared_phrases_are_allowed_and_the_first_enabled_command_wins() {
        let mut commands = validate(vec![
            command("открой браузер, запусти firefox", "start one"),
            command("запусти   FIREFOX!", "start two"),
        ])
        .expect("duplicate phrases across commands are allowed");
        let matcher = CommandMatcher::new(&commands);
        assert_eq!(
            matcher.detect(&[fragment("запусти firefox")]),
            CommandState::Matched(0)
        );
        commands[0].enabled = false;
        let matcher = CommandMatcher::new(&commands);
        assert_eq!(
            matcher.detect(&[fragment("запусти firefox")]),
            CommandState::Matched(1)
        );
    }

    #[test]
    fn keeps_shared_phrases_when_loading_manual_edits() {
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
        assert_eq!(sanitized[1].phrase, "запусти firefox, открой почту");
        assert_eq!(sanitized[1].title, "запусти firefox");
    }

    #[test]
    fn round_trips_through_disk() -> Result<(), String> {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-commands-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let commands = vec![CustomCommand {
            id: "cmd-firefox".to_owned(),
            title: "Firefox".to_owned(),
            phrase: "открой браузер, запусти firefox".to_owned(),
            action: "start \"\" \"C:\\Program Files\\Mozilla Firefox\\firefox.exe\"".to_owned(),
            mode: LaunchMode::WinR,
            toggle: false,
            action2: String::new(),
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
        assert_eq!(sanitized[0].mode, LaunchMode::Cmd);
        assert!(!sanitized[0].toggle);
        assert!(sanitized[0].action2.is_empty());
        assert!(!sanitized[0].id.is_empty());
    }

    #[test]
    fn toggle_mode_requires_a_second_action_and_normal_mode_clears_it() {
        let mut toggling = command("включи vpn", "vpn on");
        toggling.toggle = true;
        assert!(validate(vec![toggling.clone()]).is_err());

        toggling.action2 = "  vpn off  ".to_owned();
        let normalized = validate(vec![toggling]).expect("toggle with two actions is valid");
        assert!(normalized[0].toggle);
        assert_eq!(normalized[0].action2, "vpn off");

        let mut normal = command("открой блокнот", "notepad.exe");
        normal.action2 = "stale".to_owned();
        let normalized = validate(vec![normal]).expect("normal command is valid");
        assert!(!normalized[0].toggle);
        assert!(normalized[0].action2.is_empty());
    }

    #[test]
    fn toggling_alternates_actions_and_shares_one_state_per_command() {
        let mut vpn = command("включи vpn, переключи vpn", "vpn on");
        vpn.id = "vpn".to_owned();
        vpn.toggle = true;
        vpn.action2 = "vpn off".to_owned();
        let mut states = ToggleStates::default();

        assert_eq!(states.next_action(&vpn), ("vpn on", false));
        states.record(&vpn, false);
        assert_eq!(states.next_action(&vpn), ("vpn off", true));
        states.record(&vpn, true);
        assert_eq!(states.next_action(&vpn), ("vpn on", false));

        let browser = command("открой firefox", "start firefox");
        assert_eq!(states.next_action(&browser), ("start firefox", false));
    }

    #[test]
    fn toggle_state_resets_when_the_command_behavior_changes() {
        let mut original = command("включи vpn", "vpn on");
        original.id = "vpn".to_owned();
        original.toggle = true;
        original.action2 = "vpn off".to_owned();
        let mut states = ToggleStates::default();
        states.record(&original, false);
        assert!(states.next_action(&original).1);

        let mut renamed = original.clone();
        renamed.title = "VPN".to_owned();
        renamed.enabled = false;
        states.retain_matching(&[original.clone()], &[renamed.clone()]);
        assert!(states.next_action(&renamed).1);

        let mut edited = renamed;
        edited.action2 = "vpn disconnect".to_owned();
        states.retain_matching(&[original.clone()], &[edited.clone()]);
        assert_eq!(states.next_action(&edited), ("vpn on", false));

        states.record(&original, false);
        states.retain_matching(&[original], &[]);
        assert!(states.flipped.is_empty());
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

        run_action(
            &format!("echo ok> \"{}\"", marker.display()),
            LaunchMode::Cmd,
        )?;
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
