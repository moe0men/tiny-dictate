//! Tray icon, the compact settings popup, and tray click handling.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, WebviewWindow};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

use crate::controller;
use crate::state::{AppShared, Phase, lock};
use crate::update;

const TRAY_ID: &str = "tiny-dictate";
const REOPEN_SUPPRESSION: Duration = Duration::from_millis(150);
const RECORDING_ICON: &[u8] = include_bytes!("../icons/tray-recording.png");

/// A click that closed the popup by taking focus away from it can be the same
/// tray click that is about to toggle the popup. Ignore that immediate reopen.
static LAST_BLUR: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether the tray currently shows the red recording icon.
static RECORDING_SHOWN: Mutex<Option<bool>> = Mutex::new(None);
/// Serializes icon updates so rapid phase changes cannot finish out of order.
static ICON_LOCK: Mutex<()> = Mutex::new(());

/// # Errors
///
/// Returns a message when the tray icon cannot be created.
pub fn setup(app: &AppHandle) -> Result<(), String> {
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("TinyDictate — ЛКМ: начать/остановить, ПКМ: настройки")
        .on_tray_icon_event(|tray, event| {
            let TrayIconEvent::Click {
                button,
                button_state: MouseButtonState::Up,
                position,
                ..
            } = event
            else {
                return;
            };

            let app = tray.app_handle();
            match button {
                MouseButton::Left => {
                    hide_menu(app);
                    if let Some(shared) = app.try_state::<Arc<AppShared>>() {
                        controller::toggle(shared.inner());
                    }
                }
                MouseButton::Right => toggle_menu(app, position.x, position.y),
                MouseButton::Middle => {}
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder
        .build(app)
        .map_err(|error| format!("не удалось создать значок в трее: {error}"))?;
    *lock(&RECORDING_SHOWN) = Some(false);
    Ok(())
}

/// Makes the tray icon red while recording (and while the final text is being
/// prepared), and restores the blue application icon afterwards. Tauri's tray
/// setters block on the main thread, so they are called from a worker thread.
pub fn reflect_phase(app: &AppHandle, phase: Phase) {
    let recording = matches!(phase, Phase::Recording | Phase::Finishing);
    {
        let mut shown = lock(&RECORDING_SHOWN);
        if *shown == Some(recording) {
            return;
        }
        *shown = Some(recording);
    }

    let app = app.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("tiny-dictate-tray-icon".to_owned())
        .spawn(move || apply_icon(&app))
    {
        eprintln!("tray: cannot update the recording indicator: {error}");
    }
}

fn apply_icon(app: &AppHandle) {
    let _guard = lock(&ICON_LOCK);
    let Some(recording) = *lock(&RECORDING_SHOWN) else {
        return;
    };
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    if recording {
        match Image::from_bytes(RECORDING_ICON) {
            Ok(icon) => {
                if let Err(error) = tray.set_icon(Some(icon)) {
                    eprintln!("tray: cannot set the recording icon: {error}");
                }
            }
            Err(error) => eprintln!("tray: cannot decode the recording icon: {error}"),
        }
    } else if let Some(icon) = app.default_window_icon().cloned()
        && let Err(error) = tray.set_icon(Some(icon))
    {
        eprintln!("tray: cannot restore the default icon: {error}");
    }

    let tooltip = if recording {
        "TinyDictate — идёт запись. ЛКМ: остановить, ПКМ: настройки"
    } else {
        "TinyDictate — ЛКМ: начать/остановить, ПКМ: настройки"
    };
    if let Err(error) = tray.set_tooltip(Some(tooltip)) {
        eprintln!("tray: cannot update the tooltip: {error}");
    }
}

/// Hides the settings popup without treating this as a focus-triggered close.
pub fn hide_menu(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("tray") {
        let _ = window.hide();
    }
}

/// Called when the popup loses focus. The next click on the tray icon should
/// close the popup rather than reopen it.
pub fn on_focus_lost(app: &AppHandle) {
    let Some(window) = app.get_webview_window("tray") else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        *lock(&LAST_BLUR) = Some(Instant::now());
    }
}

fn toggle_menu(app: &AppHandle, cursor_x: f64, cursor_y: f64) {
    let Some(window) = app.get_webview_window("tray") else {
        return;
    };

    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }

    if let Some(blurred_at) = *lock(&LAST_BLUR)
        && blurred_at.elapsed() < REOPEN_SUPPRESSION
    {
        return;
    }
    *lock(&LAST_BLUR) = None;

    if let Err(error) = position_menu(&window, cursor_x, cursor_y) {
        eprintln!("tray: cannot position the settings popup: {error}");
    }
    if let Err(error) = window.show() {
        eprintln!("tray: cannot show the settings popup: {error}");
        return;
    }
    if let Err(error) = window.set_focus() {
        eprintln!("tray: cannot focus the settings popup: {error}");
    }
    if let Err(error) = app.emit("tray:opened", ()) {
        eprintln!("tray: cannot notify the settings popup: {error}");
    }
    if let Some(shared) = app.try_state::<Arc<AppShared>>() {
        update::auto_check(shared.inner());
    }
}

fn position_menu(window: &WebviewWindow, cursor_x: f64, cursor_y: f64) -> Result<(), String> {
    let size = window
        .outer_size()
        .map_err(|error| format!("не удалось узнать размер панели: {error}"))?;
    let scale = window
        .scale_factor()
        .map_err(|error| format!("не удалось узнать масштаб экрана: {error}"))?;
    let work = work_area()?;
    let margin = (10.0 * scale).round() as i32;
    let gap = (12.0 * scale).round() as i32;
    let width = i32::try_from(size.width).map_err(|_| "панель слишком широкая".to_owned())?;
    let height = i32::try_from(size.height).map_err(|_| "панель слишком высокая".to_owned())?;

    let min_x = work.left + margin;
    let max_x = work.right - width - margin;
    let min_y = work.top + margin;
    let max_y = work.bottom - height - margin;

    let cursor_x = cursor_x.round() as i32;
    let cursor_y = cursor_y.round() as i32;
    let mut x = cursor_x - width / 2;
    x = x.clamp(min_x, max_x.max(min_x));

    let mut y = cursor_y - height - gap;
    if y < min_y {
        y = cursor_y + gap;
    }
    y = y.clamp(min_y, max_y.max(min_y));

    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| format!("не удалось переместить панель: {error}"))
}

fn work_area() -> Result<RECT, String> {
    let mut rect = RECT::default();
    // SAFETY: SPI_GETWORKAREA writes one RECT into the provided pointer. `rect` is a
    // valid, properly aligned writable RECT for the duration of the call.
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut rect).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .map_err(|error| format!("не удалось определить рабочую область экрана: {error}"))?;
    }
    Ok(rect)
}
