//! The transparent always-on-top overlay window and its placement.

use std::ffi::c_void;
use std::sync::Mutex;

use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, LogicalSize, Manager, PhysicalPosition, WebviewWindow};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetWindowLongPtrW, SystemParametersInfoW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::settings::{Corner, OverlayMode, Settings};
use crate::state::lock;

/// Last applied native backdrop state; avoids resetting the effect on every
/// unrelated settings change.
static GLASS_ACTIVE: Mutex<Option<bool>> = Mutex::new(None);

fn overlay_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window("overlay")
        .ok_or_else(|| "окно оверлея не найдено".to_owned())
}

fn dimensions(mode: OverlayMode) -> (f64, f64) {
    match mode {
        OverlayMode::Indicator => (80.0, 80.0),
        OverlayMode::Captions => (420.0, 152.0),
        OverlayMode::Both => (476.0, 152.0),
    }
}

/// Applies the window styles that keep the overlay from taking keyboard focus,
/// then hides it until dictation starts.
///
/// # Errors
///
/// Returns a message when the overlay window is missing or a Win32/Tauri window call fails.
pub fn setup(app: &AppHandle) -> Result<(), String> {
    let window = overlay_window(app)?;
    apply_no_activate(&window)?;
    window
        .set_ignore_cursor_events(true)
        .map_err(|error| format!("не удалось сделать оверлей прозрачным для мыши: {error}"))?;
    window
        .hide()
        .map_err(|error| format!("не удалось скрыть оверлей: {error}"))
}

fn apply_no_activate(window: &WebviewWindow) -> Result<(), String> {
    let tauri_hwnd = window
        .hwnd()
        .map_err(|error| format!("не удалось получить окно оверлея: {error}"))?;
    let hwnd = HWND(tauri_hwnd.0);
    // SAFETY: `hwnd` is the live window handle returned by Tauri. The two calls
    // only read and update the extended window style flags of that window.
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flags = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, current | flags as isize);
    }
    Ok(())
}

/// Resizes and moves the overlay for the current mode and corner.
///
/// # Errors
///
/// Returns a message when the overlay window, monitor work area, or window geometry is unavailable.
pub fn configure(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    let window = overlay_window(app)?;
    if let Err(error) = set_glass(&window, settings.overlay != OverlayMode::Indicator) {
        eprintln!("overlay: cannot update the glass effect: {error}");
    }
    let (width, height) = dimensions(settings.overlay);
    window
        .set_size(LogicalSize::new(width, height))
        .map_err(|error| format!("не удалось изменить размер оверлея: {error}"))?;
    position(&window, settings.corner)
}

fn set_glass(window: &WebviewWindow, enabled: bool) -> Result<(), String> {
    let mut applied = lock(&GLASS_ACTIVE);
    if *applied == Some(enabled) {
        return Ok(());
    }
    let effects = if enabled {
        EffectsBuilder::new().effect(Effect::Acrylic).build()
    } else {
        EffectsBuilder::new().build()
    };
    window
        .set_effects(effects)
        .map_err(|error| error.to_string())?;
    *applied = Some(enabled);
    Ok(())
}

fn position(window: &WebviewWindow, corner: Corner) -> Result<(), String> {
    let size = window
        .outer_size()
        .map_err(|error| format!("не удалось узнать размер оверлея: {error}"))?;
    let scale = window
        .scale_factor()
        .map_err(|error| format!("не удалось узнать масштаб экрана: {error}"))?;
    let work = work_area()?;
    let margin = (16.0 * scale).round() as i32;
    let width = i32::try_from(size.width).map_err(|_| "оверлей слишком широкий".to_owned())?;
    let height = i32::try_from(size.height).map_err(|_| "оверлей слишком высокий".to_owned())?;

    let x = match corner {
        Corner::TopLeft | Corner::BottomLeft => work.left + margin,
        Corner::TopRight | Corner::BottomRight => work.right - width - margin,
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => work.top + margin,
        Corner::BottomLeft | Corner::BottomRight => work.bottom - height - margin,
    };

    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| format!("не удалось переместить оверлей: {error}"))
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

/// Shows the overlay after matching its geometry to the current settings.
///
/// # Errors
///
/// Returns a message when the overlay window cannot be resized, placed, or shown.
pub fn show_overlay(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    configure(app, settings)?;
    let window = overlay_window(app)?;
    window
        .show()
        .map_err(|error| format!("не удалось показать оверлей: {error}"))
}

/// # Errors
///
/// Returns a message when the overlay window cannot be hidden.
pub fn hide_overlay(app: &AppHandle) -> Result<(), String> {
    let window = overlay_window(app)?;
    window
        .hide()
        .map_err(|error| format!("не удалось скрыть оверлей: {error}"))
}
