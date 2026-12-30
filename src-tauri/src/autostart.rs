//! Per-user autorun through the Windows `CurrentVersion\Run` registry key.

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_WRITE};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "TinyDictate";

fn read_value(subkey: &str, value_name: &str) -> Option<String> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(subkey, KEY_QUERY_VALUE)
        .ok()?;
    key.get_value::<String, _>(value_name).ok()
}

fn set_enabled_in(
    subkey: &str,
    value_name: &str,
    enabled: bool,
    command: Option<&str>,
) -> Result<(), String> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey_with_flags(subkey, KEY_WRITE)
        .map_err(|error| format!("не удалось открыть раздел реестра для автозапуска: {error}"))?;

    if enabled {
        let command = command
            .ok_or_else(|| "не указана команда автозапуска".to_owned())?
            .to_owned();
        key.set_value(value_name, &command)
            .map_err(|error| format!("не удалось включить автозапуск: {error}"))
    } else {
        match key.delete_value(value_name) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("не удалось выключить автозапуск: {error}")),
        }
    }
}

fn quote_exe_path(path: &std::path::Path) -> String {
    format!("\"{}\"", path.to_string_lossy())
}

fn command_matches_exe(value: &str, exe: &std::path::Path) -> bool {
    value.trim().trim_matches('"').to_lowercase()
        == exe.to_string_lossy().trim_matches('"').to_lowercase()
}

fn command_for_current_exe() -> Result<String, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("не удалось определить путь приложения: {error}"))?;
    Ok(quote_exe_path(&exe))
}

/// Whether the Run entry exists and points at the currently running exe.
#[must_use]
pub fn is_enabled() -> bool {
    let Some(value) = read_value(RUN_KEY, VALUE_NAME) else {
        return false;
    };
    std::env::current_exe().map_or(true, |exe| command_matches_exe(&value, &exe))
}

/// Adds or removes the current user's login entry for TinyDictate.
///
/// # Errors
///
/// Returns a message when the executable path cannot be resolved or the
/// registry value cannot be written or removed.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let command = if enabled {
        Some(command_for_current_exe()?)
    } else {
        None
    };
    set_enabled_in(RUN_KEY, VALUE_NAME, enabled, command.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_compares_the_exe_path() {
        let path = std::path::Path::new(r"C:\Program Files\TinyDictate\tiny-dictate.exe");
        let command = quote_exe_path(path);
        assert_eq!(
            command,
            "\"C:\\Program Files\\TinyDictate\\tiny-dictate.exe\""
        );
        assert!(command_matches_exe(&command, path));
        assert!(command_matches_exe(
            "\"c:\\program files\\tinydictate\\tiny-dictate.exe\"",
            path
        ));
        assert!(!command_matches_exe(
            "\"C:\\Other\\tiny-dictate.exe\"",
            path
        ));
    }
}
