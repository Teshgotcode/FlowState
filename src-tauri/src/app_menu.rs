//! The macOS menu bar shown while the settings window is open.
//!
//! Tauri's default menu labels its items in English whatever the app's
//! language, so FlowState builds the same menu from the `tray` strings of the
//! UI language and rebuilds it when that language changes.

use crate::settings;
use crate::tray_i18n::{get_tray_translations, TrayStrings};
use tauri::menu::{Menu, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Wry};

fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let language = settings::get_settings(app).app_language;
    let strings = get_tray_translations(Some(language));
    let english = get_tray_translations(Some("en".to_string()));
    // A locale without the key gets "" from build.rs; English beats a blank item.
    let label = |pick: fn(&TrayStrings) -> &String| -> String {
        let text = pick(&strings);
        if text.is_empty() {
            pick(&english).clone()
        } else {
            text.clone()
        }
    };
    let separator = || PredefinedMenuItem::separator(app);

    let app_menu = Submenu::with_items(
        app,
        "FlowState",
        true,
        &[
            &PredefinedMenuItem::about(app, Some(&label(|s| &s.app_menu_about)), None)?,
            &separator()?,
            &PredefinedMenuItem::services(app, Some(&label(|s| &s.app_menu_services)))?,
            &separator()?,
            &PredefinedMenuItem::hide(app, Some(&label(|s| &s.app_menu_hide)))?,
            &PredefinedMenuItem::hide_others(app, Some(&label(|s| &s.app_menu_hide_others)))?,
            &PredefinedMenuItem::show_all(app, Some(&label(|s| &s.app_menu_show_all)))?,
            &separator()?,
            &PredefinedMenuItem::quit(app, Some(&label(|s| &s.app_menu_quit)))?,
        ],
    )?;
    let file_menu = Submenu::with_items(
        app,
        label(|s| &s.app_menu_file),
        true,
        &[&PredefinedMenuItem::close_window(
            app,
            Some(&label(|s| &s.app_menu_close_window)),
        )?],
    )?;
    let edit_menu = Submenu::with_items(
        app,
        label(|s| &s.app_menu_edit),
        true,
        &[
            &PredefinedMenuItem::undo(app, Some(&label(|s| &s.app_menu_undo)))?,
            &PredefinedMenuItem::redo(app, Some(&label(|s| &s.app_menu_redo)))?,
            &separator()?,
            &PredefinedMenuItem::cut(app, Some(&label(|s| &s.app_menu_cut)))?,
            &PredefinedMenuItem::copy(app, Some(&label(|s| &s.app_menu_copy)))?,
            &PredefinedMenuItem::paste(app, Some(&label(|s| &s.app_menu_paste)))?,
            &PredefinedMenuItem::select_all(app, Some(&label(|s| &s.app_menu_select_all)))?,
        ],
    )?;
    let view_menu = Submenu::with_items(
        app,
        label(|s| &s.app_menu_view),
        true,
        &[&PredefinedMenuItem::fullscreen(
            app,
            Some(&label(|s| &s.app_menu_full_screen)),
        )?],
    )?;
    let window_menu = Submenu::with_items(
        app,
        label(|s| &s.app_menu_window),
        true,
        &[
            &PredefinedMenuItem::minimize(app, Some(&label(|s| &s.app_menu_minimize)))?,
            &PredefinedMenuItem::maximize(app, Some(&label(|s| &s.app_menu_zoom)))?,
            &separator()?,
            &PredefinedMenuItem::close_window(app, Some(&label(|s| &s.app_menu_close_window)))?,
        ],
    )?;

    Menu::with_items(
        app,
        &[&app_menu, &file_menu, &edit_menu, &view_menu, &window_menu],
    )
}

/// Install (or replace) the menu bar in the current UI language.
pub fn apply(app: &AppHandle) {
    match build(app) {
        Ok(menu) => {
            if let Err(err) = app.set_menu(menu) {
                log::error!("Failed to set the app menu: {err}");
            }
        }
        Err(err) => log::error!("Failed to build the app menu: {err}"),
    }
}
