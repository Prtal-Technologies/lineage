//! Lineage — a local-first desktop genealogy application.
//!
//! Usage: `lineage [path/to/tree.lineage]`

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod camera;

use std::path::PathBuf;

fn main() -> eframe::Result {
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Lineage")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 400.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Lineage",
        options,
        Box::new(move |_cc| Ok(Box::new(app::LineageApp::new(initial)))),
    )
}
