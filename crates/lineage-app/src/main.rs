//! Lineage — a local-first desktop genealogy application.
//!
//! Usage: `lineage [path/to/tree.lineage]`

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod camera;
mod icon;
mod menu;
mod portraits;
mod privacy_export;
mod ribbon_icons;
mod theme;
mod timeline_view;

use std::path::PathBuf;

fn main() -> eframe::Result {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Lineage")
            .with_app_id("lineage")
            .with_icon(icon::icon_data())
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Lineage",
        options,
        Box::new(move |cc| {
            let mut app = app::LineageApp::new(initial);
            if let Some(theme) = cc
                .storage
                .and_then(|s| s.get_string(theme::STORAGE_KEY))
                .and_then(|s| theme::Theme::from_key(&s))
            {
                app.set_theme(theme);
            }
            if let Some(on) = cc
                .storage
                .and_then(|s| s.get_string(app::AUTO_FORMAT_PLACES_KEY))
                .and_then(|s| s.parse::<bool>().ok())
            {
                app.set_auto_format_places(on);
            }
            if let Some(on) = cc
                .storage
                .and_then(|s| s.get_string(app::MINIMAP_KEY))
                .and_then(|s| s.parse::<bool>().ok())
            {
                app.set_show_minimap(on);
            }
            if let Some(on) = cc
                .storage
                .and_then(|s| s.get_string(app::PORTRAITS_KEY))
                .and_then(|s| s.parse::<bool>().ok())
            {
                app.set_show_portraits(on);
            }
            if let Some(ids) = cc.storage.and_then(|s| s.get_string(app::MODULES_KEY)) {
                app.set_enabled_modules_from_storage(&ids);
            }
            // Data packs: a local folder only (offline; nothing is fetched).
            app.set_default_pack_dir(eframe::storage_dir("lineage").map(|d| d.join("packs")));
            if let Some(dir) = cc.storage.and_then(|s| s.get_string(app::PACK_DIR_KEY)) {
                app.set_pack_dir_from_storage(&dir);
            }
            if let Some(ids) = cc.storage.and_then(|s| s.get_string(app::PACKS_KEY)) {
                app.set_enabled_packs_from_storage(&ids);
            }
            app.refresh_packs();
            #[cfg(target_os = "macos")]
            app.install_native_menu(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}
