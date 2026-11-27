//! The Lineage desktop UI: toolbar, tree canvas and inspector.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Key, KeyboardShortcut, Modifiers,
    Pos2, Rect, Sense, Stroke, StrokeKind,
};
use lineage_core::{
    GedcomImportResult, History, PersonData, PersonId, Restored, TreeDocument, TreeLayout,
    TreeLayoutEngine, FILE_EXTENSION, GEDCOM_EXTENSION, MAX_PARENTS,
};

use crate::camera::Camera;

const FIT_MARGIN: f32 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    New,
    Open,
    ImportGedcom,
    Quit,
}

/// Most import warnings listed in the status-bar hover text.
const MAX_WARNINGS_SHOWN: usize = 20;

/// Relationship kind for linking an existing person to the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkKind {
    Parent,
    Partner,
    Child,
}

impl LinkKind {
    fn label(self) -> &'static str {
        match self {
            LinkKind::Parent => "Parent",
            LinkKind::Partner => "Partner",
            LinkKind::Child => "Child",
        }
    }
}

/// Inspector text field, used to coalesce typing into one undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextField {
    Name,
    Birth,
    Death,
    Notes,
}

/// Cache key for link candidates: (revision, selected, kind, query).
type LinkCacheKey = (u64, PersonId, LinkKind, String);

/// Height of the scrollable link-candidate list in the inspector.
const LINK_LIST_HEIGHT: f32 = 200.0;

pub struct LineageApp {
    doc: TreeDocument,
    layout: TreeLayout,
    engine: TreeLayoutEngine,
    layout_dirty: bool,

    path: Option<PathBuf>,
    /// Undo/redo steps; also the source of truth for unsaved changes.
    history: History,
    /// Open text-edit session: its undo step was recorded when typing began
    /// and later keystrokes in the same field extend it.
    text_edit: Option<(PersonId, TextField)>,
    /// Inspector text field holding keyboard focus this frame.
    text_focus: Option<(PersonId, TextField)>,
    title_shown: String,

    selected: Option<PersonId>,
    camera: Camera,
    fit_requested: bool,
    center_requested: Option<PersonId>,
    focus_name: bool,

    search: String,
    search_results: Vec<PersonId>,
    search_index: usize,

    status: String,
    /// Warnings from the last GEDCOM import, shown in the status bar until
    /// the document is replaced.
    import_warnings: Vec<String>,
    error: Option<String>,
    confirm_delete: Option<PersonId>,
    confirm_discard: Option<PendingAction>,
    allow_close: bool,

    link_kind: LinkKind,
    link_query: String,
    /// Bumped on every document change; keys the candidate cache.
    revision: u64,
    /// (revision, selected, kind, query) -> valid link candidates.
    link_cache: Option<(LinkCacheKey, Vec<PersonId>)>,
}

impl LineageApp {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let mut app = Self {
            doc: TreeDocument::new(),
            layout: TreeLayout::default(),
            engine: TreeLayoutEngine::default(),
            layout_dirty: true,
            path: None,
            history: History::default(),
            text_edit: None,
            text_focus: None,
            title_shown: String::new(),
            selected: None,
            camera: Camera::default(),
            fit_requested: true,
            center_requested: None,
            focus_name: false,
            search: String::new(),
            search_results: Vec::new(),
            search_index: 0,
            status: "Ready".into(),
            import_warnings: Vec::new(),
            error: None,
            confirm_delete: None,
            confirm_discard: None,
            allow_close: false,
            link_kind: LinkKind::Parent,
            link_query: String::new(),
            revision: 0,
            link_cache: None,
        };
        if let Some(path) = initial {
            app.open_path(&path);
        }
        app
    }

    // ----- document lifecycle -------------------------------------------

    fn replace_document(&mut self, doc: TreeDocument, path: Option<PathBuf>) {
        self.revision += 1;
        self.doc = doc;
        self.path = path;
        self.history.reset();
        self.text_edit = None;
        self.text_focus = None;
        self.selected = None;
        self.layout_dirty = true;
        self.fit_requested = true;
        self.confirm_delete = None;
        self.import_warnings.clear();
        self.refresh_search();
    }

    fn new_document(&mut self) {
        self.replace_document(TreeDocument::new(), None);
        self.status = "New tree".into();
    }

    fn file_dialog(&self) -> rfd::FileDialog {
        let mut d = rfd::FileDialog::new().add_filter("Lineage tree", &[FILE_EXTENSION]);
        if let Some(dir) = self.path.as_deref().and_then(Path::parent) {
            d = d.set_directory(dir);
        }
        d
    }

    fn open_dialog(&mut self) {
        if let Some(path) = self.file_dialog().set_title("Open Tree").pick_file() {
            self.open_path(&path);
        }
    }

    fn open_path(&mut self, path: &Path) {
        match lineage_core::load(path) {
            Ok(doc) => {
                let n = doc.len();
                self.replace_document(doc, Some(path.to_path_buf()));
                self.status = format!("Opened {} ({n} people)", display_file(path));
            }
            Err(e) => self.error = Some(format!("Could not open {}:\n{e}", path.display())),
        }
    }

    fn gedcom_dialog(&self) -> rfd::FileDialog {
        let mut d = rfd::FileDialog::new().add_filter("GEDCOM", &[GEDCOM_EXTENSION, "GED"]);
        if let Some(dir) = self.path.as_deref().and_then(Path::parent) {
            d = d.set_directory(dir);
        }
        d
    }

    fn import_dialog(&mut self) {
        if let Some(path) = self.gedcom_dialog().set_title("Import GEDCOM").pick_file() {
            self.import_path(&path);
        }
    }

    /// Replaces the document with an imported GEDCOM tree. The result has
    /// no `.lineage` path and a fresh history, and counts as unsaved so the
    /// user is asked before it is discarded. On failure nothing changes.
    fn import_path(&mut self, path: &Path) {
        match lineage_core::load_gedcom_file(path) {
            Ok(GedcomImportResult {
                document, warnings, ..
            }) => {
                let n = document.len();
                self.replace_document(document, None);
                self.history.mark_unsaved();
                self.import_warnings = warnings.iter().map(ToString::to_string).collect();
                self.status = format!("Imported {} ({n} people)", display_file(path));
                if !warnings.is_empty() {
                    self.status
                        .push_str(&format!(" with {} warning(s)", warnings.len()));
                }
            }
            Err(e) => self.error = Some(format!("Could not import {}:\n{e}", path.display())),
        }
    }

    fn export_dialog(&mut self) {
        let stem = self
            .path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Family".into());
        let Some(mut path) = self
            .gedcom_dialog()
            .set_title("Export GEDCOM")
            .set_file_name(format!("{stem}.{GEDCOM_EXTENSION}"))
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(GEDCOM_EXTENSION);
        }
        self.export_to(&path);
    }

    /// Writes the document as GEDCOM. Does not change the document's path
    /// or its saved state: an export is a copy, not a save.
    fn export_to(&mut self, path: &Path) -> bool {
        if self.path.as_deref().is_some_and(|cur| same_file(path, cur)) {
            self.error = Some(format!(
                "Could not export {}:\nthat is the open tree's .lineage file. \
                 Choose a different file name for the GEDCOM copy.",
                path.display()
            ));
            return false;
        }
        match lineage_core::save_gedcom_file(&self.doc, path) {
            Ok(()) => {
                self.status = format!("Exported {}", display_file(path));
                true
            }
            Err(e) => {
                self.error = Some(format!("Could not export {}:\n{e}", path.display()));
                false
            }
        }
    }

    /// Saves to the current path, or asks for one. Returns true on success.
    fn save(&mut self) -> bool {
        match self.path.clone() {
            Some(p) => self.save_to(&p),
            None => self.save_as(),
        }
    }

    fn save_as(&mut self) -> bool {
        let name = self
            .path
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("Family.{FILE_EXTENSION}"));
        let Some(mut path) = self
            .file_dialog()
            .set_title("Save Tree As")
            .set_file_name(name)
            .save_file()
        else {
            return false;
        };
        if path.extension().is_none() {
            path.set_extension(FILE_EXTENSION);
        }
        self.save_to(&path)
    }

    fn save_to(&mut self, path: &Path) -> bool {
        match lineage_core::save(&self.doc, path) {
            Ok(()) => {
                self.path = Some(path.to_path_buf());
                // Close any typing session so later keystrokes start a new
                // undo step and correctly mark the document modified again.
                self.end_text_edit();
                self.history.mark_saved();
                self.status = format!("Saved {}", display_file(path));
                true
            }
            Err(e) => {
                self.error = Some(format!("Could not save {}:\n{e}", path.display()));
                false
            }
        }
    }

    /// Runs `action` now, or asks to discard unsaved changes first.
    fn request(&mut self, action: PendingAction) {
        // Flush a no-op typing session first so it can't fake unsaved changes.
        self.end_text_edit();
        if self.is_modified() {
            self.confirm_discard = Some(action);
        } else {
            self.perform(action);
        }
    }

    fn perform(&mut self, action: PendingAction) {
        match action {
            PendingAction::New => self.new_document(),
            PendingAction::Open => self.open_dialog(),
            PendingAction::ImportGedcom => self.import_dialog(),
            PendingAction::Quit => self.allow_close = true,
        }
    }

    // ----- edits ---------------------------------------------------------

    fn is_modified(&self) -> bool {
        self.history.is_modified()
    }

    fn mark_structure_changed(&mut self) {
        self.revision += 1;
        self.layout_dirty = true;
        self.refresh_search();
    }

    /// Runs a document mutation, recording an undo step if it succeeds.
    fn mutate<T, E>(&mut self, f: impl FnOnce(&mut TreeDocument) -> Result<T, E>) -> Result<T, E> {
        self.end_text_edit();
        let before = self.doc.clone();
        let r = f(&mut self.doc);
        if r.is_ok() {
            self.history.record(before, self.selected);
        }
        r
    }

    /// Applies an inspector text edit. The first change in a field opens a
    /// session and records one undo step; further keystrokes extend it.
    fn edit_text(&mut self, id: PersonId, field: TextField, data: PersonData) {
        if self.text_edit != Some((id, field)) {
            self.end_text_edit();
            self.history.record(self.doc.clone(), self.selected);
            self.text_edit = Some((id, field));
        }
        if self.doc.update_person(id, data).is_ok() {
            self.revision += 1;
            self.refresh_search();
        }
    }

    /// Closes the typing session, dropping its step if nothing changed.
    fn end_text_edit(&mut self) {
        if self.text_edit.take().is_some() {
            self.history.drop_last_if_unchanged(&self.doc);
        }
    }

    fn undo(&mut self) {
        self.end_text_edit();
        if !self.history.can_undo() {
            return;
        }
        let current = std::mem::take(&mut self.doc);
        if let Some(r) = self.history.undo(current, self.selected) {
            self.apply_restored(r, "Undo");
        }
    }

    fn redo(&mut self) {
        self.end_text_edit();
        if !self.history.can_redo() {
            return;
        }
        let current = std::mem::take(&mut self.doc);
        if let Some(r) = self.history.redo(current, self.selected) {
            self.apply_restored(r, "Redo");
        }
    }

    fn apply_restored(&mut self, r: Restored, what: &str) {
        self.doc = r.doc;
        self.selected = r.selection;
        if self.confirm_delete.is_some_and(|id| !self.doc.contains(id)) {
            self.confirm_delete = None;
        }
        self.status = what.into();
        self.mark_structure_changed();
    }

    fn select_new(&mut self, id: PersonId) {
        self.selected = Some(id);
        self.center_requested = Some(id);
        self.focus_name = true;
        self.mark_structure_changed();
    }

    fn add_unconnected(&mut self) {
        let r = self.mutate(|d| d.add_person(PersonData::named("New person")));
        self.apply_add(r);
    }

    fn apply_add(&mut self, result: Result<PersonId, lineage_core::TreeError>) {
        match result {
            Ok(id) => self.select_new(id),
            Err(e) => self.status = format!("Cannot add: {e}"),
        }
    }

    /// Checks whether `other` can be linked to `id` as `kind`.
    fn can_link(&self, id: PersonId, other: PersonId, kind: LinkKind) -> bool {
        match kind {
            LinkKind::Parent => self.doc.can_link_parent(other, id).is_ok(),
            LinkKind::Child => self.doc.can_link_parent(id, other).is_ok(),
            LinkKind::Partner => self.doc.can_link_partners(id, other).is_ok(),
        }
    }

    fn link_existing(&mut self, id: PersonId, other: PersonId, kind: LinkKind) {
        let r = self.mutate(|d| match kind {
            LinkKind::Parent => d.link_parent(other, id),
            LinkKind::Child => d.link_parent(id, other),
            LinkKind::Partner => d.link_partners(id, other),
        });
        match r {
            Ok(()) => {
                self.status = format!(
                    "Linked {} as {}",
                    self.name_of(other),
                    kind.label().to_lowercase()
                );
                self.mark_structure_changed();
            }
            Err(e) => self.status = format!("Cannot link: {e}"),
        }
    }

    fn unlink(&mut self, id: PersonId, other: PersonId, kind: LinkKind) {
        let removed = self.mutate(|d| {
            let removed = match kind {
                LinkKind::Parent => d.unlink_parent(other, id),
                LinkKind::Child => d.unlink_parent(id, other),
                LinkKind::Partner => d.unlink_partners(id, other),
            };
            removed.then_some(()).ok_or(())
        });
        if removed.is_ok() {
            self.status = format!("Unlinked {}", self.name_of(other));
            self.mark_structure_changed();
        }
    }

    fn name_of(&self, id: PersonId) -> String {
        self.doc
            .person(id)
            .map(|p| p.display_name().to_owned())
            .unwrap_or_default()
    }

    /// Every person that can validly be linked to `id` as the current kind,
    /// filtered by the link query. Cached until the document, selection,
    /// kind or query changes, since validity checks walk the tree.
    fn link_candidates(&mut self, id: PersonId) -> Vec<PersonId> {
        let key = (self.revision, id, self.link_kind, self.link_query.clone());
        if let Some((k, v)) = &self.link_cache {
            if *k == key {
                return v.clone();
            }
        }
        let pool: Vec<PersonId> = if self.link_query.trim().is_empty() {
            self.doc.person_ids().collect()
        } else {
            self.doc.search_people(&self.link_query)
        };
        let v: Vec<PersonId> = pool
            .into_iter()
            .filter(|&o| o != id && self.can_link(id, o, self.link_kind))
            .collect();
        self.link_cache = Some((key, v.clone()));
        v
    }

    fn delete(&mut self, id: PersonId) {
        if let Ok(p) = self.mutate(|d| d.delete_person(id)) {
            self.status = format!("Deleted {}", p.display_name());
            if self.selected == Some(id) {
                self.selected = None;
            }
            self.mark_structure_changed();
        }
    }

    // ----- search --------------------------------------------------------

    fn refresh_search(&mut self) {
        self.search_results = self.doc.search_people(&self.search);
        if self.search_index >= self.search_results.len() {
            self.search_index = 0;
        }
    }

    fn goto_result(&mut self, step: isize) {
        let n = self.search_results.len();
        if n == 0 {
            return;
        }
        self.search_index = (self.search_index as isize + step).rem_euclid(n as isize) as usize;
        let id = self.search_results[self.search_index];
        self.selected = Some(id);
        self.center_requested = Some(id);
    }

    // ----- UI ------------------------------------------------------------

    fn update_title(&mut self, ctx: &egui::Context) {
        let name = self
            .path
            .as_deref()
            .map(display_file)
            .unwrap_or_else(|| "Untitled".into());
        let title = format!(
            "{}{name} — Lineage",
            if self.is_modified() { "• " } else { "" }
        );
        if title != self.title_shown {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title_shown = title;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let sc = |m, k| KeyboardShortcut::new(m, k);
        let shift_cmd = Modifiers::COMMAND | Modifiers::SHIFT;
        // Order matters: check the more specific Shift+Cmd+S first.
        if ctx.input_mut(|i| i.consume_shortcut(&sc(shift_cmd, Key::S))) {
            self.save_as();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&sc(Modifiers::COMMAND, Key::S))) {
            self.save();
        }
        if ctx.input_mut(|i| i.consume_shortcut(&sc(Modifiers::COMMAND, Key::O))) {
            self.request(PendingAction::Open);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&sc(Modifiers::COMMAND, Key::N))) {
            self.request(PendingAction::New);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&sc(Modifiers::COMMAND, Key::Num0))) {
            self.fit_requested = true;
        }
        // A focused text field keeps Cmd/Ctrl+Z for its own text undo.
        if !ctx.text_edit_focused() {
            // Shift+Cmd+Z first: the plain Cmd+Z pattern ignores Shift.
            if ctx.input_mut(|i| {
                i.consume_shortcut(&sc(shift_cmd, Key::Z))
                    || i.consume_shortcut(&sc(Modifiers::COMMAND, Key::Y))
            }) {
                self.redo();
            }
            if ctx.input_mut(|i| i.consume_shortcut(&sc(Modifiers::COMMAND, Key::Z))) {
                self.undo();
            }
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            return;
        }
        // Flush a no-op typing session first so it can't fake unsaved changes.
        self.end_text_edit();
        if self.is_modified() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_discard = Some(PendingAction::Quit);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("New")
                .on_hover_text("New tree (Ctrl/Cmd+N)")
                .clicked()
            {
                self.request(PendingAction::New);
            }
            if ui
                .button("Open…")
                .on_hover_text("Open a .lineage file (Ctrl/Cmd+O)")
                .clicked()
            {
                self.request(PendingAction::Open);
            }
            if ui
                .button("Save")
                .on_hover_text("Save (Ctrl/Cmd+S)")
                .clicked()
            {
                self.save();
            }
            if ui
                .button("Save As…")
                .on_hover_text("Save as (Shift+Ctrl/Cmd+S)")
                .clicked()
            {
                self.save_as();
            }
            if ui
                .button("Import GEDCOM…")
                .on_hover_text("Replace this tree with a GEDCOM 5.5.1 / 7.0 file")
                .clicked()
            {
                self.request(PendingAction::ImportGedcom);
            }
            if ui
                .button("Export GEDCOM…")
                .on_hover_text("Save a copy as GEDCOM 5.5.1 (.ged)")
                .clicked()
            {
                self.export_dialog();
            }
            ui.separator();
            if ui
                .add_enabled(self.history.can_undo(), egui::Button::new("Undo"))
                .on_hover_text("Undo (Ctrl/Cmd+Z)")
                .clicked()
            {
                self.undo();
            }
            if ui
                .add_enabled(self.history.can_redo(), egui::Button::new("Redo"))
                .on_hover_text("Redo (Shift+Ctrl/Cmd+Z or Ctrl/Cmd+Y)")
                .clicked()
            {
                self.redo();
            }
            ui.separator();
            if ui
                .button("+ Person")
                .on_hover_text("Add an unconnected person")
                .clicked()
            {
                self.add_unconnected();
            }
            ui.separator();
            if ui
                .button("Fit All")
                .on_hover_text("Show the whole tree (Ctrl/Cmd+0)")
                .clicked()
            {
                self.fit_requested = true;
            }
            ui.label(format!("{:.0}%", self.camera.zoom * 100.0));
            ui.separator();

            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search people…")
                    .desired_width(180.0),
            );
            if resp.changed() {
                self.search_index = 0;
                self.refresh_search();
                if !self.search_results.is_empty() {
                    self.goto_result(0);
                }
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let shift = ui.input(|i| i.modifiers.shift);
                self.goto_result(if shift { -1 } else { 1 });
                resp.request_focus();
            }
            if !self.search.trim().is_empty() {
                let n = self.search_results.len();
                if n == 0 {
                    ui.label("No matches");
                } else {
                    ui.label(format!("{} of {n}", self.search_index + 1));
                    if ui.small_button("◀").clicked() {
                        self.goto_result(-1);
                    }
                    if ui.small_button("▶").clicked() {
                        self.goto_result(1);
                    }
                }
            }
        });
    }

    fn inspector(&mut self, ui: &mut egui::Ui) {
        ui.heading("Inspector");
        ui.separator();
        let Some(id) = self.selected.filter(|id| self.doc.contains(*id)) else {
            ui.label("Select a person on the canvas to edit them.");
            ui.add_space(8.0);
            ui.label(format!("{} people in tree", self.doc.len()));
            return;
        };

        // Edit a copy so the pre-edit document is still intact when the
        // first keystroke of a session records its undo step.
        if let Some(mut data) = self.doc.person(id).map(|p| p.data.clone()) {
            let mut edited = None;
            let mut track = |r: &egui::Response, field: TextField| {
                if r.changed() {
                    edited = Some(field);
                }
                if r.has_focus() {
                    self.text_focus = Some((id, field));
                }
            };
            let focus_name = std::mem::take(&mut self.focus_name);
            egui::Grid::new("person_fields")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Name");
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut data.name).desired_width(f32::INFINITY),
                    );
                    if focus_name {
                        r.request_focus();
                    }
                    track(&r, TextField::Name);
                    ui.end_row();
                    ui.label("Born");
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut data.birth)
                            .hint_text("e.g. 1850")
                            .desired_width(f32::INFINITY),
                    );
                    track(&r, TextField::Birth);
                    ui.end_row();
                    ui.label("Died");
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut data.death).desired_width(f32::INFINITY),
                    );
                    track(&r, TextField::Death);
                    ui.end_row();
                });
            ui.label("Notes");
            let r = ui.add(
                egui::TextEdit::multiline(&mut data.notes)
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            track(&r, TextField::Notes);
            if let Some(field) = edited {
                self.edit_text(id, field, data);
            }
        }

        ui.add_space(8.0);
        let parents = self.doc.parents_of(id);
        ui.horizontal_wrapped(|ui| {
            let can_parent = parents.len() < MAX_PARENTS;
            if ui
                .add_enabled(can_parent, egui::Button::new("+ Add Parent"))
                .on_disabled_hover_text("Already has two parents")
                .clicked()
            {
                let r = self.mutate(|d| d.add_parent(id, PersonData::named("New parent")));
                self.apply_add(r);
            }
            if ui.button("+ Add Partner").clicked() {
                let r = self.mutate(|d| d.add_partner(id, PersonData::named("New partner")));
                self.apply_add(r);
            }
            if ui
                .button("+ Add Child")
                .on_hover_text(
                    "If this person has exactly one partner, they become the other parent",
                )
                .clicked()
            {
                let r = self.mutate(|d| d.add_child(id, PersonData::named("New child")));
                self.apply_add(r);
            }
        });
        ui.add_space(4.0);
        if ui
            .add(egui::Button::new(
                egui::RichText::new("Delete").color(Color32::from_rgb(200, 60, 60)),
            ))
            .clicked()
        {
            self.confirm_delete = Some(id);
        }

        ui.add_space(12.0);
        ui.separator();
        let groups = [
            ("Parents", LinkKind::Parent, self.doc.parents_of(id)),
            ("Partners", LinkKind::Partner, self.doc.partners_of(id)),
            ("Children", LinkKind::Child, self.doc.children_of(id)),
        ];
        let mut unlink = None;
        for (label, kind, ids) in groups {
            ui.strong(label);
            if ids.is_empty() {
                ui.weak("none");
            }
            for rid in ids {
                let name = self.name_of(rid);
                ui.horizontal(|ui| {
                    if ui
                        .small_button("✕")
                        .on_hover_text(format!(
                            "Remove {} link (keeps the person)",
                            kind.label().to_lowercase()
                        ))
                        .clicked()
                    {
                        unlink = Some((rid, kind));
                    }
                    if ui.link(name).clicked() {
                        self.selected = Some(rid);
                        self.center_requested = Some(rid);
                    }
                });
            }
            ui.add_space(4.0);
        }
        if let Some((rid, kind)) = unlink {
            self.unlink(id, rid, kind);
        }

        ui.separator();
        ui.strong("Link existing person");
        ui.horizontal(|ui| {
            ui.label("as");
            egui::ComboBox::from_id_salt("link_kind")
                .selected_text(self.link_kind.label())
                .show_ui(ui, |ui| {
                    for k in [LinkKind::Parent, LinkKind::Partner, LinkKind::Child] {
                        ui.selectable_value(&mut self.link_kind, k, k.label());
                    }
                });
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.link_query)
                .hint_text("Filter by name…")
                .desired_width(f32::INFINITY),
        );
        let candidates = self.link_candidates(id);
        if candidates.is_empty() {
            ui.weak("No one can be linked this way.");
        } else {
            ui.weak(format!("{} can be linked", candidates.len()));
        }
        let mut chosen = None;
        let row_h = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
        egui::ScrollArea::vertical()
            .id_salt("link_candidates")
            .max_height(LINK_LIST_HEIGHT)
            .auto_shrink([false, true])
            .show_rows(ui, row_h, candidates.len(), |ui, range| {
                for &cand in &candidates[range] {
                    let Some(p) = self.doc.person(cand) else {
                        continue;
                    };
                    if ui.button(candidate_label(p)).clicked() {
                        chosen = Some(cand);
                    }
                }
            });
        if let Some(other) = chosen {
            self.link_existing(id, other, self.link_kind);
        }
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        if self.layout_dirty {
            self.layout = self.engine.layout(&self.doc);
            self.layout_dirty = false;
        }
        let canvas = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(canvas, Sense::click_and_drag());
        let painter = ui.painter_at(canvas);
        let visuals = ui.visuals().clone();
        painter.rect_filled(canvas, 0.0, visuals.extreme_bg_color);

        // --- camera requests
        if self.fit_requested && canvas.width() > 1.0 {
            if self.layout.nodes.is_empty() {
                self.camera = Camera::default();
            } else {
                self.camera.fit(canvas, self.layout.bounds, FIT_MARGIN);
            }
            self.fit_requested = false;
        }
        if let Some(id) = self.center_requested.take() {
            if let Some(r) = self.layout.rect(id) {
                self.camera.center_on(r);
            }
        }

        // --- input: pan / zoom / select
        if resp.dragged() {
            self.camera.pan_screen(resp.drag_delta());
        }
        if resp.hovered() {
            let (zoom, scroll, pointer) = ui.input(|i| {
                (
                    i.zoom_delta(),
                    i.smooth_scroll_delta(),
                    i.pointer.hover_pos(),
                )
            });
            let anchor = pointer.unwrap_or(canvas.center());
            if zoom != 1.0 {
                self.camera.zoom_at(canvas, anchor, zoom);
            }
            if scroll != egui::Vec2::ZERO {
                self.camera.pan_screen(scroll);
            }
        }
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let w = self.camera.to_world(canvas, pos);
                self.selected = self.layout.hit_test(w.x, w.y);
            }
        }

        // --- empty state
        if self.doc.is_empty() {
            painter.text(
                canvas.center() - vec2(0.0, 20.0),
                Align2::CENTER_CENTER,
                "This tree is empty",
                FontId::proportional(20.0),
                visuals.weak_text_color(),
            );
            let btn = Rect::from_center_size(canvas.center() + vec2(0.0, 20.0), vec2(160.0, 32.0));
            if ui.put(btn, egui::Button::new("Add first person")).clicked() {
                self.add_unconnected();
            }
            return;
        }

        let cam = self.camera;
        let z = cam.zoom;
        let line = Stroke::new(
            (1.5 * z).clamp(1.0, 3.0),
            visuals.widgets.noninteractive.fg_stroke.color,
        );
        let to_s = |r: lineage_core::Rect| cam.rect_to_screen(canvas, r);

        // --- edges: partners
        for (a, b) in self.doc.partner_links() {
            let (Some(ra), Some(rb)) = (self.layout.rect(a), self.layout.rect(b)) else {
                continue;
            };
            let (sa, sb) = (to_s(ra), to_s(rb));
            let (l, r) = if sa.center().x <= sb.center().x {
                (sa, sb)
            } else {
                (sb, sa)
            };
            if (sa.center().y - sb.center().y).abs() < 0.5 {
                let y = l.center().y;
                painter.line_segment([pos2(l.right(), y), pos2(r.left(), y)], line);
            } else {
                painter.line_segment([l.center(), r.center()], line);
            }
        }

        // --- edges: parent → child elbows, drawn from a couple's midpoint
        let half_gap = self.engine.config.generation_gap * 0.5 * z;
        for child in self.doc.person_ids() {
            let Some(rc) = self.layout.rect(child).map(to_s) else {
                continue;
            };
            let parents = self.doc.parents_of(child);
            let couple = match parents.as_slice() {
                [a, b] if self.doc.are_partners(*a, *b) => {
                    match (self.layout.rect(*a), self.layout.rect(*b)) {
                        (Some(ra), Some(rb)) if ra.y == rb.y => Some((to_s(ra), to_s(rb))),
                        _ => None,
                    }
                }
                _ => None,
            };
            let starts: Vec<Pos2> = if let Some((sa, sb)) = couple {
                vec![pos2((sa.center().x + sb.center().x) / 2.0, sa.center().y)]
            } else {
                parents
                    .iter()
                    .filter_map(|p| self.layout.rect(*p).map(to_s))
                    .map(|r| r.center_bottom())
                    .collect()
            };
            let end = rc.center_top();
            for s in starts {
                let mid_y = end.y - half_gap;
                let pts = [s, pos2(s.x, mid_y), pos2(end.x, mid_y), end];
                painter.add(egui::Shape::line(pts.to_vec(), line));
            }
        }

        // --- nodes
        let hits: std::collections::BTreeSet<PersonId> =
            self.search_results.iter().copied().collect();
        let name_font = FontId::proportional((14.0 * z).max(1.0));
        let date_font = FontId::proportional((11.0 * z).max(1.0));
        let radius = CornerRadius::same((8.0 * z).clamp(0.0, 255.0) as u8);
        let hover_world = resp.hover_pos().map(|p| cam.to_world(canvas, p));
        let hovered = hover_world.and_then(|w| self.layout.hit_test(w.x, w.y));
        for person in self.doc.people() {
            let Some(r) = self.layout.rect(person.id).map(to_s) else {
                continue;
            };
            if !r.intersects(canvas) {
                continue;
            }
            let selected = self.selected == Some(person.id);
            let is_hit = hits.contains(&person.id);
            let fill = if selected {
                visuals.selection.bg_fill
            } else if hovered == Some(person.id) {
                visuals.widgets.hovered.bg_fill
            } else {
                visuals.widgets.inactive.bg_fill
            };
            let stroke = if selected {
                Stroke::new(2.5, visuals.selection.stroke.color)
            } else if is_hit {
                Stroke::new(2.0, Color32::from_rgb(230, 170, 40))
            } else {
                Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color)
            };
            painter.rect(r, radius, fill, stroke, StrokeKind::Inside);
            if z >= 0.25 {
                let text_color = if selected {
                    visuals.selection.stroke.color
                } else {
                    visuals.text_color()
                };
                let max_chars = ((r.width() / (7.5 * z)) as usize).max(3);
                let lifespan = person.lifespan();
                let name_pos = if lifespan.is_empty() {
                    r.center()
                } else {
                    r.center() - vec2(0.0, 9.0 * z)
                };
                painter.text(
                    name_pos,
                    Align2::CENTER_CENTER,
                    truncate(person.display_name(), max_chars),
                    name_font.clone(),
                    text_color,
                );
                if !lifespan.is_empty() {
                    painter.text(
                        r.center() + vec2(0.0, 11.0 * z),
                        Align2::CENTER_CENTER,
                        truncate(&lifespan, max_chars),
                        date_font.clone(),
                        visuals.weak_text_color(),
                    );
                }
            }
        }

        if hovered.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        } else if resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.confirm_delete {
            let name = self
                .doc
                .person(id)
                .map(|p| p.display_name().to_owned())
                .unwrap_or_default();
            let mut decision = None;
            let modal = egui::Modal::new(egui::Id::unique("confirm_delete")).show(ctx, |ui| {
                ui.heading("Delete person?");
                ui.label(format!(
                    "Delete “{name}” and all of their relationships? You can undo this with Ctrl/Cmd+Z."
                ));
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
            if modal.should_close() && decision.is_none() {
                decision = Some(false);
            }
            if let Some(d) = decision {
                self.confirm_delete = None;
                if d {
                    self.delete(id);
                }
            }
        }

        if let Some(action) = self.confirm_discard {
            let mut decision: Option<Option<bool>> = None; // Some(Some(save?)) or Some(None)=cancel
            let modal = egui::Modal::new(egui::Id::unique("confirm_discard")).show(ctx, |ui| {
                ui.heading("Unsaved changes");
                ui.label("Save changes to this tree first?");
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        decision = Some(Some(true));
                    }
                    if ui.button("Don't Save").clicked() {
                        decision = Some(Some(false));
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(None);
                    }
                });
            });
            if modal.should_close() && decision.is_none() {
                decision = Some(None);
            }
            if let Some(d) = decision {
                self.confirm_discard = None;
                let proceed = match d {
                    Some(true) => self.save(),
                    Some(false) => true,
                    None => false,
                };
                if proceed {
                    // Unsaved changes are cleared only by an actual save or by
                    // the document being replaced (New / successful Open), so a
                    // cancelled Open dialog keeps the unsaved-changes guard.
                    self.perform(action);
                    if action == PendingAction::Quit {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        }

        if let Some(msg) = self.error.clone() {
            let modal = egui::Modal::new(egui::Id::unique("error")).show(ctx, |ui| {
                ui.heading("Error");
                ui.label(&msg);
                ui.button("OK").clicked()
            });
            if modal.inner || modal.should_close() {
                self.error = None;
            }
        }
    }
}

impl eframe::App for LineageApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let modal_open =
            self.confirm_delete.is_some() || self.confirm_discard.is_some() || self.error.is_some();
        if !modal_open {
            self.handle_shortcuts(&ctx);
        }
        self.handle_close(&ctx);
        self.text_focus = None;

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                if !self.import_warnings.is_empty() {
                    ui.label(
                        egui::RichText::new(format!(
                            "⚠ {} import warning(s)",
                            self.import_warnings.len()
                        ))
                        .color(Color32::from_rgb(230, 170, 40)),
                    )
                    .on_hover_text(warnings_summary(&self.import_warnings));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak("Drag to pan · Ctrl/Cmd+scroll or pinch to zoom");
                });
            });
        });
        egui::Panel::right("inspector")
            .resizable(true)
            .default_size(300.0)
            .min_size(240.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.inspector(ui));
            });
        egui::CentralPanel::no_frame().show(ui, |ui| self.canvas(ui));
        // Typing session ends once its field loses focus (blur, selecting
        // another person, clicking elsewhere).
        if self.text_edit.is_some() && self.text_edit != self.text_focus {
            self.end_text_edit();
        }

        self.dialogs(&ctx);
        self.update_title(&ctx);
    }
}

/// Label for a link candidate: id first so duplicate names are distinguishable.
fn candidate_label(p: &lineage_core::Person) -> String {
    let span = p.lifespan();
    if span.is_empty() {
        format!("Link {} {}", p.id, p.display_name())
    } else {
        format!("Link {} {} ({span})", p.id, p.display_name())
    }
}

/// Hover text listing import warnings, capped at [`MAX_WARNINGS_SHOWN`].
fn warnings_summary(warnings: &[String]) -> String {
    let mut lines: Vec<String> = warnings
        .iter()
        .take(MAX_WARNINGS_SHOWN)
        .map(|w| format!("• {w}"))
        .collect();
    if warnings.len() > MAX_WARNINGS_SHOWN {
        lines.push(format!("…and {} more", warnings.len() - MAX_WARNINGS_SHOWN));
    }
    lines.join("\n")
}

/// Whether `a` and `b` name the same file, comparing canonical paths (a
/// missing file is resolved through its parent directory) and, where
/// supported, the files' identity, so links and case-insensitive spellings
/// are caught too.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
    }
    fn normalize(p: &Path) -> Option<PathBuf> {
        if let Ok(c) = p.canonicalize() {
            return Some(c);
        }
        let dir = match p.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        Some(dir.canonicalize().ok()?.join(p.file_name()?))
    }
    match (normalize(a), normalize(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn display_file(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("ünïcödé names", 5), "ünïc…");
    }

    #[test]
    fn candidate_label_includes_id() {
        let mut d = TreeDocument::new();
        let a = d.add_person(PersonData::named("Sam")).unwrap();
        let b = d
            .add_person(PersonData {
                name: "Sam".into(),
                birth: "1900".into(),
                ..PersonData::default()
            })
            .unwrap();
        assert_eq!(candidate_label(d.person(a).unwrap()), "Link #1 Sam");
        assert_eq!(
            candidate_label(d.person(b).unwrap()),
            "Link #2 Sam (b. 1900)"
        );
    }

    fn app_with_person() -> (LineageApp, PersonId) {
        let mut app = LineageApp::new(None);
        app.add_unconnected();
        let id = app.selected.expect("new person is selected");
        (app, id)
    }

    fn type_into(app: &mut LineageApp, id: PersonId, field: TextField, text: &str) {
        for ch in text.chars() {
            let mut data = app.doc.person(id).unwrap().data.clone();
            match field {
                TextField::Name => data.name.push(ch),
                TextField::Birth => data.birth.push(ch),
                TextField::Death => data.death.push(ch),
                TextField::Notes => data.notes.push(ch),
            }
            app.edit_text(id, field, data);
        }
    }

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lineage-undo-{tag}-{}.{FILE_EXTENSION}",
            std::process::id()
        ))
    }

    #[test]
    fn structural_edits_undo_and_redo() {
        let (mut app, a) = app_with_person();
        assert!(app.is_modified());
        app.undo();
        assert!(app.doc.is_empty());
        assert_eq!(app.selected, None);
        assert!(!app.is_modified(), "back at the pristine new document");
        app.redo();
        assert!(app.doc.contains(a));
        assert_eq!(app.selected, Some(a));

        let r = app.mutate(|d| d.add_partner(a, PersonData::named("B")));
        let b = r.unwrap();
        app.unlink(a, b, LinkKind::Partner);
        assert!(!app.doc.are_partners(a, b));
        app.undo();
        assert!(app.doc.are_partners(a, b));
        let c = app
            .mutate(|d| d.add_person(PersonData::named("C")))
            .unwrap();
        assert!(!app.history.can_redo(), "new edit clears redo");
        app.link_existing(c, a, LinkKind::Child);
        assert_eq!(app.doc.parents_of(a), vec![c]);
        app.undo();
        assert!(app.doc.parents_of(a).is_empty());
    }

    #[test]
    fn failed_mutation_records_nothing() {
        let (mut app, a) = app_with_person();
        let steps = app.history.undo_len();
        app.link_existing(a, a, LinkKind::Partner);
        app.unlink(a, PersonId(42), LinkKind::Parent);
        assert_eq!(app.history.undo_len(), steps);
    }

    #[test]
    fn typing_coalesces_into_one_step_per_field_session() {
        let (mut app, a) = app_with_person();
        let after_add = app.history.undo_len();
        type_into(&mut app, a, TextField::Name, " Smith");
        assert_eq!(app.history.undo_len(), after_add + 1);
        type_into(&mut app, a, TextField::Birth, "1900");
        assert_eq!(app.history.undo_len(), after_add + 2, "new field, new step");
        app.end_text_edit();

        app.undo();
        let p = app.doc.person(a).unwrap();
        assert_eq!(p.data.name, "New person Smith");
        assert_eq!(p.data.birth, "");
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.name, "New person");
        app.redo();
        app.redo();
        assert_eq!(app.doc.person(a).unwrap().data.birth, "1900");
    }

    #[test]
    fn refocusing_same_field_after_blur_starts_new_step() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::Notes, "ab");
        app.end_text_edit();
        type_into(&mut app, a, TextField::Notes, "cd");
        app.end_text_edit();
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.notes, "ab");
    }

    #[test]
    fn undo_while_typing_reverts_whole_session() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::Name, "xyz");
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.name, "New person");
        assert_eq!(app.text_edit, None);
    }

    #[test]
    fn noop_typing_session_is_dropped_and_modified_clears() {
        let (mut app, a) = app_with_person();
        app.history.mark_saved();
        let steps = app.history.undo_len();
        type_into(&mut app, a, TextField::Name, "x");
        assert!(app.is_modified());
        let mut data = app.doc.person(a).unwrap().data.clone();
        data.name.pop();
        app.edit_text(a, TextField::Name, data);
        app.end_text_edit();
        assert_eq!(app.history.undo_len(), steps);
        assert!(!app.is_modified());
    }

    #[test]
    fn save_clears_modified_and_undo_redo_toggles_it() {
        let path = temp_path("save");
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::Name, "!");
        assert!(app.save_to(&path));
        assert!(!app.is_modified());
        // Typing after a save mid-session opens a new step and is a change.
        type_into(&mut app, a, TextField::Name, "?");
        assert!(app.is_modified());
        app.undo();
        assert!(!app.is_modified(), "undo back to the saved state");
        assert_eq!(app.doc.person(a).unwrap().data.name, "New person!");
        app.redo();
        assert!(app.is_modified(), "redo returns the unsaved change");
        app.undo();
        app.undo();
        assert!(app.is_modified(), "undo past the saved state");
        let _ = std::fs::remove_file(&path);
    }

    /// Type a char into a focused field and erase it, without blurring.
    fn noop_typing_still_focused(app: &mut LineageApp, id: PersonId) {
        type_into(app, id, TextField::Name, "x");
        let mut data = app.doc.person(id).unwrap().data.clone();
        data.name.pop();
        app.edit_text(id, TextField::Name, data);
        assert!(app.text_edit.is_some(), "session still open");
    }

    #[test]
    fn new_after_noop_typing_does_not_prompt_discard() {
        let path = temp_path("new-noop");
        let (mut app, a) = app_with_person();
        assert!(app.save_to(&path));
        noop_typing_still_focused(&mut app, a);
        app.request(PendingAction::New);
        assert_eq!(app.confirm_discard, None);
        assert!(app.doc.is_empty(), "New ran without a prompt");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn real_typing_still_prompts_discard() {
        let path = temp_path("new-real");
        let (mut app, a) = app_with_person();
        assert!(app.save_to(&path));
        type_into(&mut app, a, TextField::Name, "x");
        app.request(PendingAction::Quit);
        assert_eq!(app.confirm_discard, Some(PendingAction::Quit));
        assert!(!app.allow_close);
        let _ = std::fs::remove_file(&path);
    }

    /// Runs one egui frame in which the window close button was pressed.
    fn request_close(app: &mut LineageApp) {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        let mut out = ctx.run_ui(input, |_| app.handle_close(&ctx));
        out.textures_delta.clear();
    }

    #[test]
    fn close_after_noop_typing_does_not_prompt_discard() {
        let path = temp_path("close-noop");
        let (mut app, a) = app_with_person();
        assert!(app.save_to(&path));
        noop_typing_still_focused(&mut app, a);
        request_close(&mut app);
        assert_eq!(app.confirm_discard, None);
        assert_eq!(app.text_edit, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn close_after_real_typing_prompts_discard() {
        let path = temp_path("close-real");
        let (mut app, a) = app_with_person();
        assert!(app.save_to(&path));
        type_into(&mut app, a, TextField::Name, "x");
        request_close(&mut app);
        assert_eq!(app.confirm_discard, Some(PendingAction::Quit));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn noop_typing_after_undo_keeps_redo() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::Birth, "1900");
        app.end_text_edit();
        app.undo();
        assert!(app.history.can_redo());
        noop_typing_still_focused(&mut app, a);
        app.end_text_edit();
        assert!(app.history.can_redo(), "no-op session preserved redo");
        app.redo();
        assert_eq!(app.doc.person(a).unwrap().data.birth, "1900");
    }

    #[test]
    fn opening_a_document_resets_history() {
        let path = temp_path("open");
        let (mut app, _) = app_with_person();
        assert!(app.save_to(&path));
        app.add_unconnected();
        app.open_path(&path);
        assert!(!app.history.can_undo());
        assert!(!app.history.can_redo());
        assert!(!app.is_modified());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn selection_falls_back_when_selected_person_is_undone() {
        let (mut app, a) = app_with_person();
        let r = app.mutate(|d| d.add_child(a, PersonData::named("C")));
        app.apply_add(r);
        let c = app.selected.unwrap();
        assert_ne!(c, a);
        app.undo();
        assert_eq!(app.selected, Some(a));
        app.redo();
        assert_eq!(app.selected, Some(c));

        app.delete(c);
        assert_eq!(app.selected, None);
        app.undo();
        assert_eq!(app.selected, Some(c), "undoing delete reselects");
        assert!(app.doc.contains(c));
        app.redo();
        assert_eq!(app.selected, None);
        assert!(!app.doc.contains(c));
    }

    #[test]
    fn undo_and_redo_without_steps_are_noops() {
        let mut app = LineageApp::new(None);
        let rev = app.revision;
        app.undo();
        app.redo();
        assert_eq!(app.revision, rev);
        assert!(app.doc.is_empty());
    }

    const SAMPLE_GED: &str = "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n1 CHAR UTF-8\n\
        0 @P1@ INDI\n1 NAME Ada /Lovelace/\n1 SEX F\n0 @P2@ INDI\n1 NAME Byron\n\
        0 @F1@ FAM\n1 HUSB @P1@\n1 CHIL @P2@\n0 TRLR\n";

    fn write_ged(tag: &str, text: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "lineage-gedcom-{tag}-{}.{GEDCOM_EXTENSION}",
            std::process::id()
        ));
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn import_replaces_tree_as_unsaved_with_fresh_history() {
        let saved = temp_path("import-src");
        let ged = write_ged("import", SAMPLE_GED);
        let (mut app, _) = app_with_person();
        assert!(app.save_to(&saved));
        app.add_unconnected();
        assert!(app.history.can_undo());

        app.import_path(&ged);
        assert_eq!(app.doc.len(), 2);
        assert_eq!(app.doc.parents_of(PersonId(2)), vec![PersonId(1)]);
        assert_eq!(app.path, None, "imported tree has no .lineage file yet");
        assert!(!app.history.can_undo());
        assert!(!app.history.can_redo());
        assert!(app.is_modified(), "imported tree must be saved explicitly");
        assert_eq!(app.selected, None);
        assert!(app.status.contains("2 people"), "{}", app.status);
        assert!(app.status.contains("1 warning"), "{}", app.status);
        assert_eq!(app.import_warnings.len(), 1);
        assert!(app.import_warnings[0].contains("INDI.SEX"));

        // Edits are undoable, and undoing back to the import stays unsaved.
        app.add_unconnected();
        app.undo();
        assert!(app.is_modified());

        // The unsaved import guards New; New clears the warnings.
        app.request(PendingAction::New);
        assert_eq!(app.confirm_discard, Some(PendingAction::New));
        app.confirm_discard = None;
        app.perform(PendingAction::New);
        assert!(app.import_warnings.is_empty());
        let _ = std::fs::remove_file(&saved);
        let _ = std::fs::remove_file(&ged);
    }

    #[test]
    fn import_request_respects_unsaved_changes_guard() {
        let (mut app, _) = app_with_person();
        assert!(app.is_modified());
        app.request(PendingAction::ImportGedcom);
        assert_eq!(app.confirm_discard, Some(PendingAction::ImportGedcom));
        assert_eq!(app.doc.len(), 1, "nothing replaced before confirmation");
    }

    #[test]
    fn failed_import_keeps_document_and_history() {
        let ged = write_ged(
            "bad",
            "0 HEAD\n0 @I1@ INDI\n0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I1@\n",
        );
        let (mut app, a) = app_with_person();
        let before = app.doc.clone();
        app.import_path(&ged);
        assert!(app.error.as_deref().unwrap().contains("Could not import"));
        assert_eq!(app.doc, before);
        assert_eq!(app.selected, Some(a));
        assert!(app.history.can_undo());
        let _ = std::fs::remove_file(&ged);
    }

    #[test]
    fn export_writes_gedcom_without_touching_saved_state() {
        let out = std::env::temp_dir().join(format!(
            "lineage-gedcom-export-{}.{GEDCOM_EXTENSION}",
            std::process::id()
        ));
        let (mut app, a) = app_with_person();
        let r = app.mutate(|d| d.add_child(a, PersonData::named("Kid")));
        app.apply_add(r);
        assert!(app.export_to(&out));
        assert!(app.is_modified(), "export is not a save");
        assert_eq!(app.path, None);
        assert!(app.status.starts_with("Exported"));
        let back = lineage_core::load_gedcom_file(&out).unwrap();
        assert_eq!(back.document, app.doc);

        assert!(!app.export_to(Path::new("/definitely/not/here/x.ged")));
        assert!(app.error.is_some());
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn export_refuses_to_overwrite_the_open_lineage_file() {
        let dir = tempfile_dir("export-same");
        let path = dir.join(format!("family.{FILE_EXTENSION}"));
        let (mut app, _) = app_with_person();
        assert!(app.save_to(&path));
        let original = std::fs::read(&path).unwrap();

        let spellings = [
            path.clone(),
            dir.join(".").join(format!("family.{FILE_EXTENSION}")),
            dir.join("sub")
                .join("..")
                .join(format!("family.{FILE_EXTENSION}")),
        ];
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for target in &spellings {
            app.error = None;
            assert!(!app.export_to(target), "{}", target.display());
            assert!(app.error.as_deref().unwrap().contains("open tree"));
            assert_eq!(std::fs::read(&path).unwrap(), original, "not overwritten");
        }
        #[cfg(unix)]
        {
            let link = dir.join("link.ged");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(!app.export_to(&link), "symlink to the open file");
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        assert!(lineage_core::load(&path).is_ok());

        // A different file in the same folder still exports.
        app.error = None;
        let other = dir.join(format!("family.{GEDCOM_EXTENSION}"));
        assert!(app.export_to(&other));
        assert!(app.error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_file_handles_missing_and_relative_paths() {
        let dir = tempfile_dir("same-file");
        let a = dir.join("a.ged");
        assert!(
            same_file(&a, &dir.join(".").join("a.ged")),
            "neither exists"
        );
        assert!(!same_file(&a, &dir.join("b.ged")));
        std::fs::write(&a, "x").unwrap();
        assert!(!same_file(&a, &dir.join("b.ged")), "one exists");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tempfile_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lineage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn warnings_summary_is_capped() {
        let w: Vec<String> = (0..25).map(|i| format!("w{i}")).collect();
        let s = warnings_summary(&w);
        assert_eq!(s.lines().count(), MAX_WARNINGS_SHOWN + 1);
        assert!(s.ends_with("…and 5 more"));
        assert_eq!(warnings_summary(&w[..1]), "• w0");
    }

    #[test]
    fn display_file_uses_file_name() {
        assert_eq!(
            display_file(Path::new("/a/b/family.lineage")),
            "family.lineage"
        );
    }
}
