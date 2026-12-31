//! The transparent always-on-top overlay window and its placement.

use std::ffi::c_void;

use tauri::{AppHandle, LogicalSize, Manager, PhysicalPosition, WebviewWindow};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetSystemMetrics, GetWindowLongPtrW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowLongPtrW, SystemParametersInfoW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::settings::{Corner, OverlayMode, Settings};

const EDGE_MARGIN: f64 = 16.0;
/// A bottom-docked Windows taskbar that hides itself still slides over the
/// bottom edge. Reserve a typical taskbar height so the overlay stays clear.
const AUTO_HIDE_TASKBAR_CLEARANCE: f64 = 48.0;

fn overlay_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window("overlay")
        .ok_or_else(|| "окно оверлея не найдено".to_owned())
}

fn dimensions(mode: OverlayMode, translation: bool) -> (f64, f64) {
    match (mode, translation) {
        (OverlayMode::Indicator, _) => (80.0, 80.0),
        (OverlayMode::Captions, false) => (420.0, 152.0),
        (OverlayMode::Both, false) => (476.0, 152.0),
        (OverlayMode::Captions, true) => (480.0, 252.0),
        (OverlayMode::Both, true) => (536.0, 252.0),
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
    configure_layout(app, settings, false)
}

/// Switches the overlay between the regular transcript size and the taller
/// two-line translator layout while recording.
///
/// # Errors
///
/// Returns a message when the overlay cannot be resized or repositioned.
pub fn set_translation_layout(
    app: &AppHandle,
    settings: &Settings,
    active: bool,
) -> Result<(), String> {
    configure_layout(app, settings, active)
}

fn configure_layout(app: &AppHandle, settings: &Settings, translation: bool) -> Result<(), String> {
    let window = overlay_window(app)?;
    let (width, height) = dimensions(settings.overlay, translation);
    window
        .set_size(LogicalSize::new(width, height))
        .map_err(|error| format!("не удалось изменить размер оверлея: {error}"))?;
    position(&window, settings.corner, width, height)
}

fn position(
    window: &WebviewWindow,
    corner: Corner,
    logical_width: f64,
    logical_height: f64,
) -> Result<(), String> {
    let scale = window
        .scale_factor()
        .map_err(|error| format!("не удалось узнать масштаб экрана: {error}"))?;
    let work = work_area()?;
    let margin = (EDGE_MARGIN * scale).round() as i32;
    let clearance = if taskbar_is_auto_hidden(&work) {
        (AUTO_HIDE_TASKBAR_CLEARANCE * scale).round() as i32
    } else {
        0
    };
    // Use the requested logical size instead of a just-resized window's
    // outer_size: the latter can still report the previous mode's geometry.
    let width = (logical_width * scale).round() as i32;
    let height = (logical_height * scale).round() as i32;

    let x = match corner {
        Corner::TopLeft | Corner::BottomLeft => work.left + margin,
        Corner::TopRight | Corner::BottomRight => work.right - width - margin,
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => work.top + margin,
        Corner::BottomLeft | Corner::BottomRight => work.bottom - height - margin - clearance,
    };

    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| format!("не удалось переместить оверлей: {error}"))
}

/// An auto-hidden taskbar does not reduce `SPI_GETWORKAREA`, so the work area
/// covers the whole primary screen. Detecting that case lets bottom-corner
/// overlays reserve space for the taskbar when it slides up.
fn taskbar_is_auto_hidden(work: &RECT) -> bool {
    // SAFETY: `GetSystemMetrics` only reads system-wide screen metrics.
    let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    screen_width > 0
        && screen_height > 0
        && work.right - work.left >= screen_width
        && work.bottom - work.top >= screen_height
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
