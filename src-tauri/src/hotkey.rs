//! A Windows global hotkey on its own message-loop thread.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

use crate::controller;
use crate::state::AppShared;

const HOTKEY_ID: i32 = 0x5444;
const HOTKEY_LABEL: &str = "Ctrl + Shift + Space";

/// Registers `Ctrl + Shift + Space` for the lifetime of the process.
///
/// # Errors
///
/// Returns a message when the hotkey thread cannot start, the key combination is already
/// taken, or registration does not confirm in time.
pub fn spawn(app: AppHandle) -> Result<(), String> {
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    thread::Builder::new()
        .name("tiny-dictate-hotkey".to_owned())
        .spawn(move || {
            // SAFETY: A null window handle associates the hotkey with this thread's message
            // queue. The registration is matched by UnregisterHotKey on the same thread.
            let registered = unsafe {
                RegisterHotKey(
                    None,
                    HOTKEY_ID,
                    MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                    u32::from(VK_SPACE.0),
                )
            };
            if let Err(error) = registered {
                let _ = ready_tx.send(Err(format!("не удалось назначить {HOTKEY_LABEL}: {error}")));
                return;
            }
            let _ = ready_tx.send(Ok(()));

            let mut message = MSG::default();
            loop {
                // SAFETY: GetMessageW writes into the initialized MSG on the stack.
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
        Ok(result) => result,
        Err(_) => Err("горячая клавиша не подтвердила регистрацию".to_owned()),
    }
}
