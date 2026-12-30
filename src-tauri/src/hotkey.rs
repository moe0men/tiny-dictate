//! Configurable Windows global hotkey with runtime re-registration.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tauri::{AppHandle, Manager};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
};

use crate::controller;
use crate::state::{AppShared, lock};

const HOTKEY_ID: i32 = 0x5444;
pub const DEFAULT_HOTKEY: &str = "Ctrl+Shift+Space";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotkeyKey {
    Letter(u8),
    Digit(u8),
    Function(u8),
    Space,
    Enter,
    Tab,
}

impl HotkeyKey {
    fn vk(self) -> u32 {
        match self {
            Self::Letter(byte) | Self::Digit(byte) => u32::from(byte),
            Self::Function(number) => 0x70 + u32::from(number) - 1,
            Self::Space => 0x20,
            Self::Enter => 0x0D,
            Self::Tab => 0x09,
        }
    }

    fn name(self) -> String {
        match self {
            Self::Letter(byte) | Self::Digit(byte) => char::from(byte).to_string(),
            Self::Function(number) => format!("F{number}"),
            Self::Space => "Space".to_owned(),
            Self::Enter => "Enter".to_owned(),
            Self::Tab => "Tab".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    key: HotkeyKey,
}

impl Default for HotkeySpec {
    fn default() -> Self {
        Self {
            ctrl: true,
            alt: false,
            shift: true,
            win: false,
            key: HotkeyKey::Space,
        }
    }
}

impl HotkeySpec {
    /// Parses a combination such as `Ctrl+Shift+Space` and canonicalizes it.
    ///
    /// # Errors
    ///
    /// Returns a message when the key is unsupported or the combination lacks Ctrl, Alt or Win.
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut win = false;
        let mut key = None;

        for raw in input.split('+') {
            let part = raw.trim();
            if part.is_empty() {
                return Err("пустая часть сочетания".to_owned());
            }
            match part.to_ascii_uppercase().as_str() {
                "CTRL" | "CONTROL" => ctrl = true,
                "ALT" => alt = true,
                "SHIFT" => shift = true,
                "WIN" | "WINDOWS" | "META" => win = true,
                _ => {
                    if key.is_some() {
                        return Err("в сочетании указано несколько клавиш".to_owned());
                    }
                    key = Some(parse_key(part)?);
                }
            }
        }

        let Some(key) = key else {
            return Err("нужно указать клавишу".to_owned());
        };
        if !(ctrl || alt || win) {
            return Err("нужен хотя бы один модификатор Ctrl, Alt или Win".to_owned());
        }
        Ok(Self {
            ctrl,
            alt,
            shift,
            win,
            key,
        })
    }

    #[must_use]
    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        if self.win {
            parts.push("Win".to_owned());
        }
        parts.push(self.key.name());
        parts.join("+")
    }

    fn modifiers(&self) -> HOT_KEY_MODIFIERS {
        let mut bits = MOD_NOREPEAT.0;
        if self.ctrl {
            bits |= MOD_CONTROL.0;
        }
        if self.alt {
            bits |= MOD_ALT.0;
        }
        if self.shift {
            bits |= MOD_SHIFT.0;
        }
        if self.win {
            bits |= MOD_WIN.0;
        }
        HOT_KEY_MODIFIERS(bits)
    }
}

fn parse_key(input: &str) -> Result<HotkeyKey, String> {
    let upper = input.trim().to_ascii_uppercase();
    match upper.as_str() {
        "SPACE" => return Ok(HotkeyKey::Space),
        "ENTER" | "RETURN" => return Ok(HotkeyKey::Enter),
        "TAB" => return Ok(HotkeyKey::Tab),
        _ => {}
    }

    let bytes = upper.as_bytes();
    if bytes.len() == 1 {
        if bytes[0].is_ascii_alphabetic() {
            return Ok(HotkeyKey::Letter(bytes[0]));
        }
        if bytes[0].is_ascii_digit() {
            return Ok(HotkeyKey::Digit(bytes[0]));
        }
    }
    if let Some(number) = upper
        .strip_prefix('F')
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|number| (1..=12).contains(number))
    {
        return Ok(HotkeyKey::Function(number));
    }

    Err(format!(
        "клавиша «{input}» не поддерживается. Доступны буквы, цифры, F1–F12, Space, Enter и Tab."
    ))
}

pub struct Registration {
    pub spec: HotkeySpec,
    thread_id: u32,
    thread: JoinHandle<()>,
}

/// Registers a new hotkey and stops the previous one only after the new one succeeds.
///
/// # Errors
///
/// Returns a message when the hotkey thread cannot start or the combination is occupied.
pub fn apply(shared: &AppShared, spec: &HotkeySpec) -> Result<(), String> {
    if lock(&shared.hotkey)
        .as_ref()
        .is_some_and(|registration| &registration.spec == spec)
    {
        return Ok(());
    }

    let (thread_id, thread) = spawn(shared.app.clone(), spec.clone())?;
    let previous = {
        let mut current = lock(&shared.hotkey);
        current.replace(Registration {
            spec: spec.clone(),
            thread_id,
            thread,
        })
    };

    if let Some(previous) = previous {
        // SAFETY: `previous.thread_id` belongs to our hotkey thread, which is running a
        // GetMessage loop. WM_QUIT ends that loop and the thread unregisters its hotkey.
        unsafe {
            if let Err(error) =
                PostThreadMessageW(previous.thread_id, WM_QUIT, WPARAM(0), LPARAM(0))
            {
                eprintln!("hotkey: cannot stop previous thread: {error}");
            }
        }
        let _ = previous.thread.join();
    }
    Ok(())
}

fn spawn(app: AppHandle, spec: HotkeySpec) -> Result<(u32, JoinHandle<()>), String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);
    let display = spec.display();
    let modifiers = spec.modifiers();
    let vk = spec.key.vk();

    let thread = thread::Builder::new()
        .name("tiny-dictate-hotkey".to_owned())
        .spawn(move || {
            // SAFETY: RegisterHotKey with a null window handle associates the hotkey with
            // this thread's message queue. The matching UnregisterHotKey runs on this thread.
            let thread_id = unsafe { GetCurrentThreadId() };
            let registered = unsafe { RegisterHotKey(None, HOTKEY_ID, modifiers, vk) };
            if let Err(error) = registered {
                let _ = ready_tx.send(Err(format!("не удалось назначить {display}: {error}")));
                return;
            }
            let _ = ready_tx.send(Ok(thread_id));

            let mut message = MSG::default();
            loop {
                // SAFETY: GetMessageW writes into the initialized MSG on this thread's stack.
                let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
                if result.0 <= 0 {
                    break;
                }
                if message.message == WM_HOTKEY && message.wParam.0 as i32 == HOTKEY_ID {
                    let shared = app.state::<Arc<AppShared>>().inner().clone();
                    controller::toggle(&shared);
                }
            }
            // SAFETY: the hotkey is registered on this thread and removed once on it.
            unsafe {
                let _ = UnregisterHotKey(None, HOTKEY_ID);
            }
        })
        .map_err(|error| format!("не удалось запустить поток горячей клавиши: {error}"))?;

    match ready_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(thread_id)) => Ok((thread_id, thread)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err("горячая клавиша не подтвердила регистрацию".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalizes_the_default() {
        let spec = HotkeySpec::parse("shift + ctrl + space").expect("default hotkey parses");
        assert_eq!(spec.display(), DEFAULT_HOTKEY);
    }

    #[test]
    fn rejects_shift_only_and_unknown_keys() {
        assert!(HotkeySpec::parse("Shift+A").is_err());
        assert!(HotkeySpec::parse("Ctrl+MediaPlay").is_err());
        assert!(HotkeySpec::parse("Ctrl+Alt").is_err());
        assert!(HotkeySpec::parse("Ctrl+A+B").is_err());
    }

    #[test]
    fn accepts_function_and_digit_keys() {
        assert_eq!(
            HotkeySpec::parse("alt+f12").expect("F12 parses").display(),
            "Alt+F12"
        );
        assert_eq!(
            HotkeySpec::parse("win+1").expect("Win+1 parses").display(),
            "Win+1"
        );
    }
}
