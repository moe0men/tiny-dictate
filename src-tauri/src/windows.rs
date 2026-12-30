//! Programmatic window creation.
//!
//! Creating the windows here (instead of in `tauri.conf.json`) lets us force a WebView2
//! data directory that is writable even when the app runs elevated with Windows
//! Administrator Protection, where `%LOCALAPPDATA%` belongs to the unprivileged user.

use std::path::PathBuf;

#[cfg(not(debug_assertions))]
use tauri::Manager;
use tauri::{AppHandle, WebviewUrl, WebviewWindowBuilder};

/// Creates the main window and the hidden overlay window.
///
/// # Errors
///
/// Returns a message when either window cannot be created.
pub fn create(app: &tauri::App) -> Result<(), String> {
    let data_dir = webview_data_dir(app.handle());

    let mut main = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("TinyDictate")
        .inner_size(720.0, 740.0)
        .min_inner_size(420.0, 560.0)
        .resizable(true)
        .center();
    if let Some(dir) = &data_dir {
        main = main.data_directory(dir.clone());
    }
    if let Some(icon) = app.default_window_icon().cloned() {
        main = main
            .icon(icon)
            .map_err(|error| format!("не удалось установить иконку окна: {error}"))?;
    }
    main.build()
        .map_err(|error| format!("не удалось создать главное окно: {error}"))?;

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
        if let Ok(dir) = app
            .path()
            .app_local_data_dir()
            .map(|dir| dir.join("webview"))
        {
            if std::fs::create_dir_all(&dir).is_ok() {
                return Some(dir);
            }
        }
        let fallback = std::env::temp_dir().join("TinyDictate").join("webview");
        std::fs::create_dir_all(&fallback).ok().map(|()| fallback)
    }
}
