//! App-level commands reachable from the menu bar.
//!
//! [`MenuAction`] is platform independent: `LineageApp::dispatch` runs it on
//! every platform. On macOS a native top menu bar (built with `muda`) sends
//! these actions; elsewhere the in-window toolbar offers the same commands.

/// A command from the menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuAction {
    About,
    Quit,
    New,
    Open,
    Save,
    SaveAs,
    ImportGedcom,
    ExportGedcom,
    ExportPng,
    ExportSvg,
    ExportPdf,
    /// Open the Export Privacy dialog: a copy with living people redacted,
    /// excluded or anonymized, written in any export format.
    ExportPrivate,
    Undo,
    Redo,
    FindDuplicates,
    FindRelationship,
    /// Open the non-modal Validate Tree… diagnostics window.
    ValidateTree,
    FitAll,
    ZoomIn,
    ZoomOut,
    ToggleMinimap,
    TogglePortraits,
    ToggleTheme,
    ToggleAutoFormatPlaces,
    /// Open the Modules… dialog of optional features.
    Modules,
    /// Open the Data Packs… dialog of installed declarative data packs.
    DataPacks,
    /// Open the fictional sample tree as an unsaved buffer (never a file).
    ExploreSample,
    /// Select the Home Person and bring them into view.
    GoToHome,
    /// Open the non-modal Timeline / Lifespan window.
    Timeline,
}

// Only the native macOS menu (and tests) read the menu metadata; elsewhere
// the toolbar calls the same actions directly.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl MenuAction {
    pub const ALL: [MenuAction; 29] = [
        MenuAction::About,
        MenuAction::Quit,
        MenuAction::New,
        MenuAction::Open,
        MenuAction::Save,
        MenuAction::SaveAs,
        MenuAction::ImportGedcom,
        MenuAction::ExportGedcom,
        MenuAction::ExportPng,
        MenuAction::ExportSvg,
        MenuAction::ExportPdf,
        MenuAction::ExportPrivate,
        MenuAction::Undo,
        MenuAction::Redo,
        MenuAction::FindDuplicates,
        MenuAction::FindRelationship,
        MenuAction::ValidateTree,
        MenuAction::FitAll,
        MenuAction::ZoomIn,
        MenuAction::ZoomOut,
        MenuAction::ToggleMinimap,
        MenuAction::TogglePortraits,
        MenuAction::ToggleTheme,
        MenuAction::ToggleAutoFormatPlaces,
        MenuAction::Modules,
        MenuAction::DataPacks,
        MenuAction::ExploreSample,
        MenuAction::GoToHome,
        MenuAction::Timeline,
    ];

    /// Stable menu item id.
    pub fn id(self) -> &'static str {
        match self {
            MenuAction::About => "lineage.about",
            MenuAction::Quit => "lineage.quit",
            MenuAction::New => "file.new",
            MenuAction::Open => "file.open",
            MenuAction::Save => "file.save",
            MenuAction::SaveAs => "file.save_as",
            MenuAction::ImportGedcom => "file.import_gedcom",
            MenuAction::ExportGedcom => "file.export_gedcom",
            MenuAction::ExportPng => "file.export_png",
            MenuAction::ExportSvg => "file.export_svg",
            MenuAction::ExportPdf => "file.export_pdf",
            MenuAction::ExportPrivate => "file.export_private",
            MenuAction::Undo => "edit.undo",
            MenuAction::Redo => "edit.redo",
            MenuAction::FindDuplicates => "edit.find_duplicates",
            MenuAction::FindRelationship => "edit.find_relationship",
            MenuAction::ValidateTree => "edit.validate_tree",
            MenuAction::FitAll => "view.fit_all",
            MenuAction::ZoomIn => "view.zoom_in",
            MenuAction::ZoomOut => "view.zoom_out",
            MenuAction::ToggleMinimap => "view.toggle_minimap",
            MenuAction::TogglePortraits => "view.toggle_portraits",
            MenuAction::ToggleTheme => "view.toggle_theme",
            MenuAction::ToggleAutoFormatPlaces => "view.auto_format_places",
            MenuAction::Modules => "view.modules",
            MenuAction::DataPacks => "view.data_packs",
            MenuAction::ExploreSample => "file.explore_sample",
            MenuAction::GoToHome => "view.go_home",
            MenuAction::Timeline => "view.timeline",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// Menu item title.
    pub fn title(self) -> &'static str {
        match self {
            MenuAction::About => "About Lineage",
            MenuAction::Quit => "Quit Lineage",
            MenuAction::New => "New",
            MenuAction::Open => "Open…",
            MenuAction::Save => "Save",
            MenuAction::SaveAs => "Save As…",
            MenuAction::ImportGedcom => "Import GEDCOM…",
            MenuAction::ExportGedcom => "Export GEDCOM…",
            MenuAction::ExportPng => "Export PNG…",
            MenuAction::ExportSvg => "Export SVG…",
            MenuAction::ExportPdf => "Export PDF…",
            MenuAction::ExportPrivate => "Export Private Copy…",
            MenuAction::Undo => "Undo",
            MenuAction::Redo => "Redo",
            MenuAction::FindDuplicates => "Find Duplicates…",
            MenuAction::FindRelationship => "Find Relationship…",
            MenuAction::ValidateTree => "Validate Tree…",
            MenuAction::FitAll => "Fit All",
            MenuAction::ZoomIn => "Zoom In",
            MenuAction::ZoomOut => "Zoom Out",
            MenuAction::ToggleMinimap => "Show Minimap",
            MenuAction::TogglePortraits => "Show Portraits on Cards",
            MenuAction::ToggleTheme => "Toggle Light/Dark Theme",
            MenuAction::ToggleAutoFormatPlaces => "Auto-format Places and Dates",
            MenuAction::Modules => "Modules…",
            MenuAction::DataPacks => "Data Packs…",
            MenuAction::ExploreSample => "Explore Sample Tree",
            MenuAction::GoToHome => "Go to Home Person",
            MenuAction::Timeline => "Timeline…",
        }
    }

    /// Keyboard shortcut in `muda` accelerator syntax ("CmdOrCtrl" is Cmd
    /// on macOS).
    pub fn accelerator(self) -> Option<&'static str> {
        Some(match self {
            MenuAction::Quit => "CmdOrCtrl+KeyQ",
            MenuAction::New => "CmdOrCtrl+KeyN",
            MenuAction::Open => "CmdOrCtrl+KeyO",
            MenuAction::Save => "CmdOrCtrl+KeyS",
            MenuAction::SaveAs => "CmdOrCtrl+Shift+KeyS",
            MenuAction::Undo => "CmdOrCtrl+KeyZ",
            MenuAction::Redo => "CmdOrCtrl+Shift+KeyZ",
            MenuAction::FitAll => "CmdOrCtrl+Digit0",
            MenuAction::ZoomIn => "CmdOrCtrl+Equal",
            MenuAction::ZoomOut => "CmdOrCtrl+Minus",
            MenuAction::ToggleTheme => "CmdOrCtrl+Shift+KeyL",
            _ => return None,
        })
    }

    /// The top-level menus and their items; `None` is a separator.
    pub fn layout() -> [(&'static str, &'static [Option<MenuAction>]); 4] {
        use MenuAction as A;
        [
            ("Lineage", &[Some(A::About), None, Some(A::Quit)]),
            (
                "File",
                &[
                    Some(A::New),
                    Some(A::Open),
                    Some(A::ExploreSample),
                    None,
                    Some(A::Save),
                    Some(A::SaveAs),
                    None,
                    Some(A::ImportGedcom),
                    Some(A::ExportGedcom),
                    None,
                    Some(A::ExportPng),
                    Some(A::ExportSvg),
                    Some(A::ExportPdf),
                    None,
                    Some(A::ExportPrivate),
                ],
            ),
            (
                "Edit",
                &[
                    Some(A::Undo),
                    Some(A::Redo),
                    None,
                    Some(A::FindDuplicates),
                    Some(A::FindRelationship),
                    Some(A::ValidateTree),
                ],
            ),
            (
                "View",
                &[
                    Some(A::FitAll),
                    Some(A::GoToHome),
                    Some(A::ZoomIn),
                    Some(A::ZoomOut),
                    Some(A::ToggleMinimap),
                    Some(A::TogglePortraits),
                    Some(A::Timeline),
                    None,
                    Some(A::ToggleTheme),
                    Some(A::ToggleAutoFormatPlaces),
                    None,
                    Some(A::Modules),
                    Some(A::DataPacks),
                ],
            ),
        ]
    }
}

#[cfg(target_os = "macos")]
pub use native::NativeMenu;

#[cfg(target_os = "macos")]
mod native {
    use std::sync::mpsc;

    use eframe::egui;
    use muda::{
        accelerator::Accelerator, CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem,
        Submenu,
    };

    use super::MenuAction;

    /// The native macOS menu bar. Keep it alive for the app's lifetime.
    pub struct NativeMenu {
        _menu: Menu,
        undo: MenuItem,
        redo: MenuItem,
        enabled: Option<(bool, bool)>,
        auto_format: CheckMenuItem,
        minimap: CheckMenuItem,
        portraits: CheckMenuItem,
        rx: mpsc::Receiver<MenuAction>,
    }

    impl NativeMenu {
        /// Builds the menu bar and installs it on NSApp. Must run on the
        /// main thread after the event loop started (eframe's app creator).
        pub fn install(ctx: &egui::Context) -> Result<Self, muda::Error> {
            let menu = Menu::new();
            let mut undo = None;
            let mut redo = None;
            let mut auto_format = None;
            let mut minimap = None;
            let mut portraits = None;
            for (title, entries) in MenuAction::layout() {
                let sub = Submenu::new(title, true);
                for entry in entries {
                    match entry {
                        Some(action) => {
                            let accel = action
                                .accelerator()
                                .map(|a| a.parse::<Accelerator>())
                                .transpose()
                                .map_err(muda::Error::AcceleratorParseError)?;
                            if matches!(
                                action,
                                MenuAction::ToggleAutoFormatPlaces
                                    | MenuAction::ToggleMinimap
                                    | MenuAction::TogglePortraits
                            ) {
                                let item = CheckMenuItem::with_id(
                                    action.id(),
                                    action.title(),
                                    true,
                                    true,
                                    accel,
                                );
                                sub.append(&item)?;
                                match action {
                                    MenuAction::ToggleMinimap => minimap = Some(item),
                                    MenuAction::TogglePortraits => portraits = Some(item),
                                    _ => auto_format = Some(item),
                                }
                                continue;
                            }
                            let item = MenuItem::with_id(action.id(), action.title(), true, accel);
                            // The app menu gets the standard Hide items
                            // between About and Quit.
                            if *action == MenuAction::Quit {
                                sub.append_items(&[
                                    &PredefinedMenuItem::hide(None),
                                    &PredefinedMenuItem::hide_others(None),
                                    &PredefinedMenuItem::show_all(None),
                                    &PredefinedMenuItem::separator(),
                                ])?;
                            }
                            sub.append(&item)?;
                            match action {
                                MenuAction::Undo => undo = Some(item),
                                MenuAction::Redo => redo = Some(item),
                                _ => {}
                            }
                        }
                        None => sub.append(&PredefinedMenuItem::separator())?,
                    }
                }
                menu.append(&sub)?;
            }
            let window = Submenu::with_items(
                "Window",
                true,
                &[
                    &PredefinedMenuItem::minimize(None),
                    &PredefinedMenuItem::fullscreen(None),
                ],
            )?;
            menu.append(&window)?;

            let (tx, rx) = mpsc::channel();
            let ctx = ctx.clone();
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                if let Some(action) = MenuAction::from_id(event.id().as_ref()) {
                    let _ = tx.send(action);
                    ctx.request_repaint();
                }
            }));
            menu.init_for_nsapp();
            // NSApp must own the main menu before it can adopt a Windows menu.
            window.set_as_windows_menu_for_nsapp();
            Ok(Self {
                _menu: menu,
                undo: undo.expect("Edit menu has Undo"),
                redo: redo.expect("Edit menu has Redo"),
                enabled: None,
                auto_format: auto_format.expect("View menu has Auto-format Places and Dates"),
                minimap: minimap.expect("View menu has Show Minimap"),
                portraits: portraits.expect("View menu has Show Portraits on Cards"),
                rx,
            })
        }

        /// Actions chosen since the last call.
        pub fn poll(&self) -> Vec<MenuAction> {
            self.rx.try_iter().collect()
        }

        /// Greys out Undo/Redo when they would do nothing.
        pub fn set_undo_redo(&mut self, undo: bool, redo: bool) {
            if self.enabled != Some((undo, redo)) {
                self.undo.set_enabled(undo);
                self.redo.set_enabled(redo);
                self.enabled = Some((undo, redo));
            }
        }

        /// Shows whether the canvas minimap is on as a check mark.
        pub fn set_minimap(&mut self, on: bool) {
            if self.minimap.is_checked() != on {
                self.minimap.set_checked(on);
            }
        }

        pub fn set_portraits(&mut self, on: bool) {
            if self.portraits.is_checked() != on {
                self.portraits.set_checked(on);
            }
        }

        /// Shows the "Auto-format Places and Dates" setting as a check mark.
        pub fn set_auto_format_places(&mut self, on: bool) {
            if self.auto_format.is_checked() != on {
                self.auto_format.set_checked(on);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_are_unique_and_round_trip() {
        let ids: HashSet<_> = MenuAction::ALL.iter().map(|a| a.id()).collect();
        assert_eq!(ids.len(), MenuAction::ALL.len());
        for a in MenuAction::ALL {
            assert_eq!(MenuAction::from_id(a.id()), Some(a));
        }
        assert_eq!(MenuAction::from_id("nope"), None);
    }

    #[test]
    fn layout_lists_every_action_once() {
        let listed: Vec<_> = MenuAction::layout()
            .iter()
            .flat_map(|(_, items)| items.iter().flatten().copied())
            .collect();
        let unique: HashSet<_> = listed.iter().copied().collect();
        assert_eq!(listed.len(), unique.len(), "no duplicates");
        assert_eq!(unique, MenuAction::ALL.into_iter().collect());
        let titles: Vec<_> = MenuAction::layout().iter().map(|(t, _)| *t).collect();
        assert_eq!(titles, ["Lineage", "File", "Edit", "View"]);
    }

    #[test]
    fn accelerators_are_unique() {
        let accels: Vec<_> = MenuAction::ALL
            .iter()
            .filter_map(|a| a.accelerator())
            .collect();
        let unique: HashSet<_> = accels.iter().collect();
        assert_eq!(accels.len(), unique.len());
        assert_eq!(MenuAction::Quit.accelerator(), Some("CmdOrCtrl+KeyQ"));
    }

    #[test]
    fn find_duplicates_is_in_the_edit_menu() {
        let a = MenuAction::FindDuplicates;
        assert_eq!(a.id(), "edit.find_duplicates");
        assert_eq!(MenuAction::from_id("edit.find_duplicates"), Some(a));
        assert_eq!(a.title(), "Find Duplicates…");
        assert_eq!(a.accelerator(), None);
        let (_, edit) = MenuAction::layout()
            .into_iter()
            .find(|(t, _)| *t == "Edit")
            .unwrap();
        assert_eq!(
            edit,
            &[
                Some(MenuAction::Undo),
                Some(MenuAction::Redo),
                None,
                Some(MenuAction::FindDuplicates),
                Some(MenuAction::FindRelationship),
                Some(MenuAction::ValidateTree),
            ]
        );
    }

    #[test]
    fn find_relationship_is_in_the_edit_menu() {
        let a = MenuAction::FindRelationship;
        assert!(MenuAction::ALL.contains(&a));
        assert_eq!(a.id(), "edit.find_relationship");
        assert_eq!(MenuAction::from_id("edit.find_relationship"), Some(a));
        assert_eq!(a.title(), "Find Relationship…");
        assert_eq!(a.accelerator(), None);
        let (_, edit) = MenuAction::layout()
            .into_iter()
            .find(|(t, _)| *t == "Edit")
            .unwrap();
        assert_eq!(
            edit[edit.len() - 2],
            Some(a),
            "listed after Find Duplicates"
        );
    }

    #[test]
    fn validate_tree_is_last_in_the_edit_menu() {
        let a = MenuAction::ValidateTree;
        assert!(MenuAction::ALL.contains(&a));
        assert_eq!(a.id(), "edit.validate_tree");
        assert_eq!(MenuAction::from_id("edit.validate_tree"), Some(a));
        assert_eq!(a.title(), "Validate Tree…");
        assert_eq!(a.accelerator(), None);
        let (_, edit) = MenuAction::layout()
            .into_iter()
            .find(|(t, _)| *t == "Edit")
            .unwrap();
        assert_eq!(edit.last(), Some(&Some(a)));
    }

    #[test]
    fn toggle_minimap_is_in_the_view_menu() {
        let a = MenuAction::ToggleMinimap;
        assert!(MenuAction::ALL.contains(&a));
        assert_eq!(a.id(), "view.toggle_minimap");
        assert_eq!(MenuAction::from_id("view.toggle_minimap"), Some(a));
        assert_eq!(a.title(), "Show Minimap");
        assert_eq!(a.accelerator(), None);
        let (_, view) = MenuAction::layout()
            .into_iter()
            .find(|(t, _)| *t == "View")
            .unwrap();
        assert_eq!(
            view,
            &[
                Some(MenuAction::FitAll),
                Some(MenuAction::GoToHome),
                Some(MenuAction::ZoomIn),
                Some(MenuAction::ZoomOut),
                Some(MenuAction::ToggleMinimap),
                Some(MenuAction::TogglePortraits),
                Some(MenuAction::Timeline),
                None,
                Some(MenuAction::ToggleTheme),
                Some(MenuAction::ToggleAutoFormatPlaces),
                None,
                Some(MenuAction::Modules),
                Some(MenuAction::DataPacks),
            ]
        );
    }

    #[test]
    fn export_private_is_in_the_file_menu_after_the_image_exports() {
        let a = MenuAction::ExportPrivate;
        assert!(MenuAction::ALL.contains(&a));
        assert_eq!(a.id(), "file.export_private");
        assert_eq!(MenuAction::from_id("file.export_private"), Some(a));
        assert_eq!(a.title(), "Export Private Copy…");
        assert_eq!(a.accelerator(), None);
        let (_, file) = MenuAction::layout()
            .into_iter()
            .find(|(t, _)| *t == "File")
            .unwrap();
        assert_eq!(file.last(), Some(&Some(a)));
        assert_eq!(file[file.len() - 3], Some(MenuAction::ExportPdf));
    }

    #[test]
    fn modules_is_in_the_view_menu() {
        let a = MenuAction::Modules;
        assert!(MenuAction::ALL.contains(&a));
        assert_eq!(MenuAction::from_id("view.modules"), Some(a));
        assert_eq!(a.title(), "Modules…");
        assert_eq!(a.accelerator(), None);
    }

    #[test]
    fn data_packs_is_in_the_view_menu_after_modules() {
        let a = MenuAction::DataPacks;
        assert!(MenuAction::ALL.contains(&a));
        assert_eq!(MenuAction::from_id("view.data_packs"), Some(a));
        assert_eq!(a.title(), "Data Packs…");
        assert_eq!(a.accelerator(), None);
        let (_, view) = MenuAction::layout()
            .into_iter()
            .find(|(t, _)| *t == "View")
            .unwrap();
        assert_eq!(
            &view[view.len() - 2..],
            &[Some(MenuAction::Modules), Some(a)]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn accelerators_parse_with_muda() {
        for a in MenuAction::ALL {
            if let Some(s) = a.accelerator() {
                s.parse::<muda::accelerator::Accelerator>()
                    .unwrap_or_else(|e| panic!("{a:?}: {s}: {e}"));
            }
        }
    }
}
