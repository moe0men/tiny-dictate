//! Tray icon: brings the window back and quits the background process.

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

/// # Errors
///
/// Returns a message when the tray menu or icon cannot be created.
pub fn setup(app: &AppHandle) -> Result<(), String> {
    let open = MenuItem::with_id(app, "open", "Открыть", true, None::<&str>)
        .map_err(|error| format!("не удалось создать меню трея: {error}"))?;
    let quit = MenuItem::with_id(app, "quit", "Выход", true, None::<&str>)
        .map_err(|error| format!("не удалось создать меню трея: {error}"))?;
    let menu = Menu::with_items(app, &[&open, &quit])
        .map_err(|error| format!("не удалось собрать меню трея: {error}"))?;

    let mut builder = TrayIconBuilder::with_id("tiny-dictate")
        .tooltip("TinyDictate")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder
        .build(app)
        .map_err(|error| format!("не удалось создать значок в трее: {error}"))?;
    Ok(())
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}
