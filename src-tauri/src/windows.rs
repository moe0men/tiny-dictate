//! Programmatic window creation.
//!
//! Creating the windows here (instead of in `tauri.conf.json`) lets us force a WebView2
//! data directory that is writable even when the app runs elevated with Windows
//! Administrator Protection, where `%LOCALAPPDATA%` belongs to the unprivileged user.

use std::path::PathBuf;

#[cfg(not(debug_assertions))]
use tauri::Manager;
use tauri::{AppHandle, WebviewUrl, WebviewWindowBuilder};

/// Creates the hidden tray settings popup and the hidden overlay window.
///
/// # Errors
///
/// Returns a message when either window cannot be created.
pub fn create(app: &tauri::App) -> Result<(), String> {
    let data_dir = webview_data_dir(app.handle());

    let mut tray = WebviewWindowBuilder::new(app, "tray", WebviewUrl::App("tray.html".into()))
        .title("TinyDictate")
        .inner_size(380.0, 500.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(false)
        .focused(false)
        .visible(false)
        .maximizable(false)
        .minimizable(false)
        .closable(false);
    if let Some(dir) = &data_dir {
        tray = tray.data_directory(dir.clone());
    }
    tray.build()
        .map_err(|error| format!("не удалось создать панель настроек: {error}"))?;

    let mut overlay =
        WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App("overlay.html".into()))
            .title("TinyDictate")
            .inner_size(476.0, 152.0)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .shadow(false)
            .focused(false)
            .focusable(false)
            .visible(false)
            .maximizable(false)
            .minimizable(false)
            .closable(false);
    if let Some(dir) = &data_dir {
        overlay = overlay.data_directory(dir.clone());
    }
    overlay
        .build()
        .map_err(|error| format!("не удалось создать окно оверлея: {error}"))?;
    Ok(())
}

fn webview_data_dir(app: &AppHandle) -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        let _ = app;
        Some(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("webview-data"),
        )
    }

    #[cfg(not(debug_assertions))]
    {
        if let Some(data_dir) = crate::portable::data_dir() {
            if let Some(webview_dir) = writable_dir(&data_dir.join("webview")) {
                return Some(webview_dir);
            }
        }
        let mut candidates = Vec::new();
        if is_elevated() {
            // With UAC/Administrator Protection, the elevated process may not be
            // able to use the profile of the unprivileged user for WebView2.
            candidates.push(std::env::temp_dir().join("TinyDictate").join("webview"));
        } else if let Ok(dir) = app.path().app_local_data_dir()
            && let Some(base) = dir.parent()
        {
            // Use the user's local Temp instead of the roaming/config folder:
            // WebView2 creates many files that do not need to roam.
            candidates.push(base.join("Temp").join("TinyDictate").join("webview"));
        }
        candidates.push(std::env::temp_dir().join("TinyDictate").join("webview"));
        if let Some(data_dir) = std::env::var_os("ProgramData") {
            candidates.push(PathBuf::from(data_dir).join("TinyDictate").join("webview"));
        }

        candidates
            .into_iter()
            .find(|dir| writable_dir(dir).is_some())
    }
}

#[cfg(not(debug_assertions))]
fn writable_dir(dir: &std::path::Path) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let probe = dir.join(format!(".write-test-{}", std::process::id()));
    std::fs::write(&probe, b"").ok()?;
    let _ = std::fs::remove_file(&probe);
    Some(dir.to_owned())
}

#[cfg(not(debug_assertions))]
fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `OpenProcessToken`
    // initializes `token` with a real handle that we close below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0_u32;
    // SAFETY: `elevation` is a valid writable buffer of the declared size and
    // `token` was opened with TOKEN_QUERY on this thread.
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    // SAFETY: `token` is owned by this function and is closed exactly once.
    unsafe {
        let _ = CloseHandle(token);
    }
    result.is_ok() && elevation.TokenIsElevated != 0
}
