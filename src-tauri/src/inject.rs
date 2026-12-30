//! Text insertion into the focused editable field and clipboard output.

use std::thread;
use std::time::{Duration, Instant};

use uiautomation::patterns::{UITextPattern, UIValuePattern};
use uiautomation::types::{ControlType, TextAttribute};
use uiautomation::variants::Value;
use uiautomation::{UIAutomation, UIElement};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    Synced,
    Deferred,
    Lost,
}

/// Types the live transcript into the focused editable field and corrects its draft
/// suffix as tinyasr revises words.
pub struct Typist {
    automation: UIAutomation,
    target_hwnd: isize,
    target_pid: u32,
    typed: String,
}

impl Typist {
    #[must_use]
    pub fn start() -> Option<Self> {
        let target_hwnd = foreground_hwnd()?;
        let automation = UIAutomation::new().ok()?;
        let element = automation.get_focused_element().ok()?;
        let target_pid = element.get_process_id().ok()?;
        if target_pid == std::process::id() || !is_editable(&element) {
            return None;
        }
        Some(Self {
            automation,
            target_hwnd,
            target_pid,
            typed: String::new(),
        })
    }

    #[must_use]
    pub fn sync(&mut self, desired: &str) -> SyncOutcome {
        if self.target_lost() {
            return SyncOutcome::Lost;
        }
        if !wait_modifiers_released(Duration::from_millis(400)) {
            return SyncOutcome::Deferred;
        }

        let (deletes, inserts) = diff(&self.typed, desired);
        if deletes == 0 && inserts.is_empty() {
            return SyncOutcome::Synced;
        }

        if deletes > 0 && !send_backspaces(deletes) {
            return SyncOutcome::Lost;
        }
        if !send_text(&inserts) {
            return SyncOutcome::Lost;
        }

        self.typed = desired.to_owned();
        SyncOutcome::Synced
    }

    fn target_lost(&self) -> bool {
        if foreground_hwnd() != Some(self.target_hwnd) {
            return true;
        }
        let Ok(element) = self.automation.get_focused_element() else {
            return true;
        };
        if element.get_process_id().ok() != Some(self.target_pid) {
            return true;
        }
        !is_editable(&element)
    }
}

fn is_editable(element: &UIElement) -> bool {
    if element.is_password().unwrap_or(true) {
        return false;
    }
    if !element.is_enabled().unwrap_or(false) || !element.is_keyboard_focusable().unwrap_or(false) {
        return false;
    }
    let Ok(control_type) = element.get_control_type() else {
        return false;
    };
    if !matches!(control_type, ControlType::Edit | ControlType::Document) {
        return false;
    }
    if let Ok(value) = element.get_pattern::<UIValuePattern>()
        && let Ok(readonly) = value.is_readonly()
    {
        return !readonly;
    }
    match control_type {
        // Some editors expose an editable Edit control without ValuePattern.
        ControlType::Edit => true,
        // Windows 11 Notepad and similar rich editors expose an editable Document
        // through TextPattern only, so ask the document range whether it is read-only.
        ControlType::Document => text_is_read_only(element) == Some(false),
        _ => false,
    }
}

fn text_is_read_only(element: &UIElement) -> Option<bool> {
    let text = element.get_pattern::<UITextPattern>().ok()?;
    let range = text.get_document_range().ok()?;
    let value = range.get_attribute_value(TextAttribute::IsReadOnly).ok()?;
    match value.get_value().ok()? {
        Value::BOOL(read_only) => Some(read_only),
        _ => None,
    }
}

fn foreground_hwnd() -> Option<isize> {
    // SAFETY: GetForegroundWindow takes no pointers and only reads the foreground window handle.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd.0 as isize)
    }
}

fn wait_modifiers_released(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if modifiers_released() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(8));
    }
}

fn modifiers_released() -> bool {
    const MODIFIERS: [VIRTUAL_KEY; 5] = [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN];
    for key in MODIFIERS {
        // SAFETY: GetAsyncKeyState only inspects the current state of a virtual key.
        let state = unsafe { GetAsyncKeyState(i32::from(key.0)) } as u16;
        if state & 0x8000 != 0 {
            return false;
        }
    }
    true
}

fn unicode_input(unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn virtual_key_input(key: VIRTUAL_KEY, key_up: bool) -> INPUT {
    let flags = if key_up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> bool {
    if inputs.is_empty() {
        return true;
    }
    let size = i32::try_from(std::mem::size_of::<INPUT>()).unwrap_or(i32::MAX);
    // SAFETY: SendInput reads the INPUT slice for the duration of the call and `size`
    // matches the ABI size of one INPUT structure.
    let sent = unsafe { SendInput(inputs, size) } as usize;
    sent == inputs.len()
}

fn send_backspaces(count: usize) -> bool {
    let mut inputs = Vec::with_capacity(count.saturating_mul(2));
    for _ in 0..count {
        inputs.push(virtual_key_input(VK_BACK, false));
        inputs.push(virtual_key_input(VK_BACK, true));
    }
    send_inputs(&inputs)
}

fn send_text(text: &str) -> bool {
    let mut inputs = Vec::new();
    for character in text.chars() {
        if character == '\r' {
            continue;
        }
        if character == '\n' {
            inputs.push(virtual_key_input(VK_RETURN, false));
            inputs.push(virtual_key_input(VK_RETURN, true));
            continue;
        }
        let mut units = [0_u16; 2];
        for unit in character.encode_utf16(&mut units) {
            inputs.push(unicode_input(*unit, false));
            inputs.push(unicode_input(*unit, true));
        }
    }
    send_inputs(&inputs)
}

fn diff(typed: &str, desired: &str) -> (usize, String) {
    let typed_chars: Vec<char> = typed.chars().collect();
    let desired_chars: Vec<char> = desired.chars().collect();
    let mut common = 0;
    let limit = typed_chars.len().min(desired_chars.len());
    while common < limit && typed_chars[common] == desired_chars[common] {
        common += 1;
    }
    (
        typed_chars.len() - common,
        desired_chars[common..].iter().collect(),
    )
}

/// Replaces the clipboard text with the finished transcript.
///
/// # Errors
///
/// Returns a message when the clipboard cannot be opened or written.
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new()
        .map_err(|error| format!("не удалось открыть буфер обмена: {error}"))?;
    clipboard
        .set_text(text.to_owned())
        .map_err(|error| format!("не удалось скопировать текст в буфер обмена: {error}"))
}

#[cfg(test)]
mod tests {
    use super::diff;

    #[test]
    fn keeps_the_unchanged_prefix() {
        assert_eq!(
            diff("Привет, мир", "Привет, мир как дела"),
            (0, " как дела".to_owned())
        );
    }

    #[test]
    fn revises_a_draft_word() {
        assert_eq!(diff("привет", "Привет,"), (6, "Привет,".to_owned()));
    }

    #[test]
    fn removes_a_temporary_ellipsis() {
        assert_eq!(diff("идея...", "идея."), (2, String::new()));
    }
}
