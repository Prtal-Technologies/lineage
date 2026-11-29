//! The Lineage desktop UI: ribbon, tree canvas and inspector.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Key, KeyboardShortcut, Modifiers,
    Pos2, Rect, Sense, Stroke, StrokeKind,
};
use lineage_core::portraits::PortraitStore;
use lineage_core::{
    card, find_relationships, modules::dynasty, normalize_date, normalize_place, prune_collapsed,
    scan_duplicates_with, suggest_dates, suggest_places_with, BranchFocus, CardFeatures, CardText,
    Confidence, DuplicateCandidate, DuplicateScan, ExportFormat, ExportOptions, GazetteerCache,
    GazetteerLoad, GedcomImportResult, History, MarriageData, MergeError, MergeField,
    MergeFieldChoice, MergePlan, MergePreview, ModuleRegistry, ModuleSet, NamePart, NotesChoice,
    PackIssue, PackManager, PackStatus, PackStore, PersonData, PersonId, PlaceIndex, PlaceSource,
    PlaceSuggestion, RelationshipPath, RelationshipSummary, Restored, ScanOptions, TreeDocument,
    TreeError, TreeLayout, TreeLayoutEngine, TreeView, DEFAULT_CANDIDATE_LIMIT, FILE_EXTENSION,
    GEDCOM_EXTENSION, MAX_PARENTS, MAX_RELATIONSHIP_PATHS,
};
use lineage_core::{
    validate_with, Severity, TimelineData, TimelineRow, TimelineScope, ValidationIssue,
    ValidationOptions, ValidationReport,
};

use crate::camera::Camera;
use crate::menu::MenuAction;
use crate::portraits::{card_regions, fit_image, paint_placeholder, ThumbnailCache};
use crate::privacy_export::{
    copy_summary, mode_effect, mode_hint, tree_summary, with_choice_extension, ExportChoice,
    PrivacyExportDialog, DISCLOSURE, OFFERED_MODES,
};
use crate::ribbon_icons::{self, IconColors, RibbonIcon};
use crate::theme::{Palette, Theme};
use crate::timeline_view::{self, YearScale};

const FIT_MARGIN: f32 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    New,
    Open,
    ImportGedcom,
    ExploreSample,
    Quit,
}

/// A button of the first-run welcome card on an empty canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WelcomeAction {
    AddFirstPerson,
    Open,
    ImportGedcom,
    ExploreSample,
    /// Hide the card for this session; the empty-tree prompt stays.
    Dismiss,
}

/// The welcome card's start buttons, in the order they are laid out.
const WELCOME_BUTTONS: [(WelcomeAction, &str); 4] = [
    (WelcomeAction::AddFirstPerson, "+ Add First Person"),
    (WelcomeAction::Open, "Open…"),
    (WelcomeAction::ImportGedcom, "Import GEDCOM…"),
    (WelcomeAction::ExploreSample, "Explore Sample Tree"),
];

/// The Home Person relationship line is recomputed only when one of these
/// changes: the document revision, the Home Person, or the person shown.
type HomeRelationKey = (u64, Option<PersonId>, PersonId);

/// A `.lineage` file that failed to open but has a valid backup, waiting
/// for the user to choose whether to open the backup instead.
#[derive(Debug)]
struct PendingRecovery {
    /// The damaged primary file; a recovered tree is saved back here.
    path: PathBuf,
    backup: PathBuf,
    document: TreeDocument,
    /// Why the primary file could not be opened.
    error: String,
}

/// Zoom step for the canvas +/- keys.
const KEY_ZOOM_STEP: f32 = 1.25;

/// Keyboard movement of the selection on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nav {
    Next,
    Prev,
    Left,
    Right,
    Up,
    Down,
}

/// A pending "add relative" choice: which co-parent a new child gets, or
/// whether a new second parent partners the existing one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AddChoice {
    Child {
        parent: PersonId,
        /// Partners and existing co-parents of `parent`, ascending by id.
        options: Vec<PersonId>,
        co_parent: Option<PersonId>,
        link_partners: bool,
    },
    Parent {
        child: PersonId,
        existing: PersonId,
        link_partners: bool,
    },
}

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
/// Marriage fields name the partner whose partnership they edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TextField {
    Name,
    Birth,
    BirthPlace,
    Death,
    DeathPlace,
    Notes,
    /// House / dynasty (with autocomplete from the tree's houses).
    House,
    /// Title or epithet.
    Title,
    /// One structured part of the name (an override of the parsed parts).
    NamePart(NamePart),
    MarriageDate(PersonId),
    MarriagePlace(PersonId),
}

impl TextField {
    /// Fields of the person themself (not of a partnership).
    const PERSON: [TextField; 13] = [
        TextField::Name,
        TextField::Birth,
        TextField::BirthPlace,
        TextField::Death,
        TextField::DeathPlace,
        TextField::Notes,
        TextField::House,
        TextField::Title,
        TextField::NamePart(NamePart::Prefix),
        TextField::NamePart(NamePart::Given),
        TextField::NamePart(NamePart::SurnamePrefix),
        TextField::NamePart(NamePart::Surname),
        TextField::NamePart(NamePart::Suffix),
    ];

    /// Stable widget id, so its egui text-undo state can be reset.
    fn widget_id(self) -> egui::Id {
        egui::Id::unique(("inspector_field", self))
    }

    /// Place fields get autocomplete and are auto-formatted on blur.
    fn is_place(self) -> bool {
        matches!(
            self,
            TextField::BirthPlace | TextField::DeathPlace | TextField::MarriagePlace(_)
        )
    }

    /// Date fields get date hints and are auto-formatted on blur.
    fn is_date(self) -> bool {
        matches!(
            self,
            TextField::Birth | TextField::Death | TextField::MarriageDate(_)
        )
    }

    /// The marriage partner whose partnership this field edits.
    fn partner(self) -> Option<PersonId> {
        match self {
            TextField::MarriageDate(p) | TextField::MarriagePlace(p) => Some(p),
            _ => None,
        }
    }

    /// How this field is tidied when it loses focus (if Auto-format is on).
    fn formatter(self) -> Option<fn(&str) -> String> {
        if self.is_place() {
            Some(normalize_place)
        } else if self.is_date() {
            Some(normalize_date)
        } else {
            None
        }
    }
}

/// Storage key of the "Auto-format places and dates" setting (the key
/// predates date formatting and is kept so the saved choice carries over).
pub const AUTO_FORMAT_PLACES_KEY: &str = "lineage.auto_format_places";
/// Storage key of the "show minimap" setting.
pub const MINIMAP_KEY: &str = "lineage.show_minimap";
pub const PORTRAITS_KEY: &str = "lineage.show_portraits";
/// Storage key of the enabled optional modules: their ids, comma
/// separated (module ids never contain commas).
pub const MODULES_KEY: &str = "lineage.enabled_modules";
/// Storage key of the enabled data packs: their ids, comma separated (pack
/// ids never contain commas).
pub const PACKS_KEY: &str = "lineage.enabled_packs";
/// Storage key of a user-chosen data pack folder; empty means the default
/// folder (`packs` in Lineage's app data folder).
pub const PACK_DIR_KEY: &str = "lineage.pack_storage_dir";

/// Most suggestions shown below a place field.
const PLACE_SUGGESTION_LIMIT: usize = 8;

/// Most suggestions shown below a date field.
const DATE_SUGGESTION_LIMIT: usize = 6;

/// Distinct places of the tree with counts, shared with the popup closure.
type TreePlaces = Arc<Vec<(String, usize)>>;

/// The last place query and its suggestions. egui asks for suggestions on
/// every frame a place field has focus; with large gazetteer packs that
/// would repeat the same search each frame.
type PlaceMemo = Option<(String, Vec<PlaceSuggestion>)>;

/// Everything a place field's popup needs: the tree's places, the place
/// index (base gazetteer plus enabled gazetteer packs) and the memo, valid
/// for exactly this pair (a new pair starts a new memo).
struct PlaceCompleter {
    tree: TreePlaces,
    index: Arc<PlaceIndex>,
    memo: Arc<Mutex<PlaceMemo>>,
}

impl PlaceCompleter {
    fn suggest(&self, query: &str) -> Vec<PlaceSuggestion> {
        let mut memo = self.memo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((q, s)) = memo.as_ref() {
            if q == query {
                return s.clone();
            }
        }
        let s = suggest_places_with(query, &self.tree, &self.index, PLACE_SUGGESTION_LIMIT);
        *memo = Some((query.to_owned(), s.clone()));
        s
    }
}

/// Popup description of a place suggestion: tree count, or for a
/// gazetteer pack place the alias it matched and its (abbreviated) kind.
/// Kept short so it never crowds out the place name; the full pack name
/// is in the Data Packs dialog.
fn place_suggestion_description(s: &PlaceSuggestion) -> Option<String> {
    match s.source {
        PlaceSource::Tree { count } => Some(format!("{count}× in tree")),
        PlaceSource::Gazetteer => None,
        PlaceSource::Pack => {
            let pack = s.pack.as_ref()?;
            let parts: Vec<String> = s
                .matched_alias
                .as_ref()
                .map(|a| format!("as “{a}”"))
                .into_iter()
                .chain(pack.kind.as_deref().map(short_place_kind))
                .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
    }
}

/// A gazetteer place kind as shown in the suggestion popup: the long
/// Census "census-designated place" as "CDP", others as they are.
fn short_place_kind(kind: &str) -> String {
    match kind {
        "census-designated place" => "CDP".to_owned(),
        other => other.to_owned(),
    }
}

/// The popup row of a place suggestion: the place name on one line, then
/// its weak description at the far right.
///
/// `CompletionPopup` sizes its popup to the field, and by default the
/// first text of a row wraps to fit, which in the narrow Inspector
/// squeezed a name into a column of single letters. Here the empty spacer
/// between name and description is the one atom that shrinks, so neither
/// text wraps and the popup grows to the widest row instead.
fn place_suggestion_row(s: PlaceSuggestion) -> egui::Suggestion {
    use egui::AtomExt as _;
    let description = place_suggestion_description(&s);
    let mut content = egui::Atoms::new(s.text.clone());
    content.push_right(egui::Atom::grow().atom_shrink(true));
    if let Some(d) = description {
        content.push_right(egui::WidgetText::from(d).weak());
    }
    egui::Suggestion::new(s.text).content(content)
}

/// Widget id of the ribbon search field.
fn search_id() -> egui::Id {
    egui::Id::unique("ribbon_search")
}

/// A tab of the ribbon at the top of the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RibbonTab {
    #[default]
    Home,
    Explore,
    Data,
    View,
}

/// One control in a ribbon group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RibbonItem {
    /// A plain button running a menu-bar command.
    Action(MenuAction),
    AddPerson,
    /// The current zoom; clicking resets it to 100%.
    ZoomLevel,
    /// Menu of PNG / SVG / PDF exports.
    ExportImage,
    /// Menu of app preferences.
    Settings,
    /// Show a branch of the tree around the selected person.
    Focus(FocusMode),
    /// Expand every collapsed branch.
    ExpandAll,
    /// Toggle the Succession highlight of rulers and their links.
    Succession,
    /// Menu of the tree's houses, to show only one of them.
    HouseFilter,
}

/// A branch focus offered in the ribbon. All but `All` are built around
/// the selected person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusMode {
    All,
    Ancestors,
    Descendants,
    Lineage,
}

impl FocusMode {
    fn of(focus: BranchFocus) -> FocusMode {
        match focus {
            BranchFocus::All => FocusMode::All,
            BranchFocus::Ancestors(_) => FocusMode::Ancestors,
            BranchFocus::Descendants(_) => FocusMode::Descendants,
            BranchFocus::Lineage(_) => FocusMode::Lineage,
        }
    }

    /// The focus of this mode around `anchor`.
    fn around(self, anchor: PersonId) -> BranchFocus {
        match self {
            FocusMode::All => BranchFocus::All,
            FocusMode::Ancestors => BranchFocus::Ancestors(anchor),
            FocusMode::Descendants => BranchFocus::Descendants(anchor),
            FocusMode::Lineage => BranchFocus::Lineage(anchor),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            FocusMode::All => "Show the whole tree",
            FocusMode::Ancestors => "Show only the selected person and their ancestors",
            FocusMode::Descendants => {
                "Show only the selected person, their descendants and their partners"
            }
            FocusMode::Lineage => "Show the selected person's ancestors and descendants",
        }
    }
}

/// A labelled group of ribbon controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RibbonGroup {
    label: &'static str,
    items: &'static [RibbonItem],
    /// Shown only while an enabled module provides this capability.
    requires: Option<lineage_core::Capability>,
}

const fn group(label: &'static str, items: &'static [RibbonItem]) -> RibbonGroup {
    RibbonGroup {
        label,
        items,
        requires: None,
    }
}

/// A group belonging to an optional module.
const fn module_group(
    label: &'static str,
    requires: lineage_core::Capability,
    items: &'static [RibbonItem],
) -> RibbonGroup {
    RibbonGroup {
        label,
        items,
        requires: Some(requires),
    }
}

const HOME_GROUPS: &[RibbonGroup] = &[
    group(
        "File",
        &[
            RibbonItem::Action(MenuAction::New),
            RibbonItem::Action(MenuAction::Open),
            RibbonItem::Action(MenuAction::Save),
            RibbonItem::Action(MenuAction::SaveAs),
        ],
    ),
    group(
        "Edit",
        &[
            RibbonItem::Action(MenuAction::Undo),
            RibbonItem::Action(MenuAction::Redo),
            RibbonItem::AddPerson,
        ],
    ),
    group(
        "Navigate",
        &[
            RibbonItem::Action(MenuAction::FitAll),
            RibbonItem::Action(MenuAction::GoToHome),
            RibbonItem::Action(MenuAction::ZoomOut),
            RibbonItem::ZoomLevel,
            RibbonItem::Action(MenuAction::ZoomIn),
        ],
    ),
];

const EXPLORE_GROUPS: &[RibbonGroup] = &[
    group(
        "Analyze",
        &[
            RibbonItem::Action(MenuAction::FindRelationship),
            RibbonItem::Action(MenuAction::FindDuplicates),
        ],
    ),
    group(
        "Focus",
        &[
            RibbonItem::Focus(FocusMode::All),
            RibbonItem::Focus(FocusMode::Ancestors),
            RibbonItem::Focus(FocusMode::Descendants),
            RibbonItem::Focus(FocusMode::Lineage),
            RibbonItem::ExpandAll,
        ],
    ),
    module_group(
        "Dynasty",
        dynasty::RIBBON,
        &[RibbonItem::Succession, RibbonItem::HouseFilter],
    ),
    group(
        "Overview",
        &[
            RibbonItem::Action(MenuAction::ToggleMinimap),
            RibbonItem::Action(MenuAction::Timeline),
        ],
    ),
];

const DATA_GROUPS: &[RibbonGroup] = &[
    group(
        "GEDCOM",
        &[
            RibbonItem::Action(MenuAction::ImportGedcom),
            RibbonItem::Action(MenuAction::ExportGedcom),
        ],
    ),
    group(
        "Export",
        &[
            RibbonItem::ExportImage,
            RibbonItem::Action(MenuAction::ExportPrivate),
        ],
    ),
    group("Quality", &[RibbonItem::Action(MenuAction::ValidateTree)]),
];

const VIEW_GROUPS: &[RibbonGroup] = &[
    group("Appearance", &[RibbonItem::Action(MenuAction::ToggleTheme)]),
    group(
        "Preferences",
        &[
            RibbonItem::Settings,
            RibbonItem::Action(MenuAction::Modules),
            RibbonItem::Action(MenuAction::DataPacks),
        ],
    ),
];

impl RibbonTab {
    const ALL: [RibbonTab; 4] = [
        RibbonTab::Home,
        RibbonTab::Explore,
        RibbonTab::Data,
        RibbonTab::View,
    ];

    fn label(self) -> &'static str {
        match self {
            RibbonTab::Home => "Home",
            RibbonTab::Explore => "Explore",
            RibbonTab::Data => "Data",
            RibbonTab::View => "View",
        }
    }

    fn groups(self) -> &'static [RibbonGroup] {
        match self {
            RibbonTab::Home => HOME_GROUPS,
            RibbonTab::Explore => EXPLORE_GROUPS,
            RibbonTab::Data => DATA_GROUPS,
            RibbonTab::View => VIEW_GROUPS,
        }
    }

    /// The groups shown with `modules` enabled: every core group plus
    /// those of enabled modules, in their declared order.
    fn visible_groups(self, modules: &ModuleSet) -> Vec<&'static RibbonGroup> {
        self.groups()
            .iter()
            .filter(|g| g.requires.is_none_or(|cap| modules.has(cap)))
            .collect()
    }
}

/// Which ribbon tab is shown and whether its body is collapsed. The tab bar
/// (with search) stays visible either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Ribbon {
    tab: RibbonTab,
    collapsed: bool,
}

impl Ribbon {
    /// Clicking the active tab toggles the body; another tab switches to
    /// it and expands the body.
    fn click_tab(&mut self, tab: RibbonTab) {
        if tab == self.tab {
            self.collapsed = !self.collapsed;
        } else {
            self.tab = tab;
            self.collapsed = false;
        }
    }

    fn toggle_collapsed(&mut self) {
        self.collapsed = !self.collapsed;
    }

    fn body_visible(&self) -> bool {
        !self.collapsed
    }
}

/// Where the ribbon drew its parts in the last frame, for tests.
#[cfg(test)]
#[derive(Debug, Default, Clone)]
struct RibbonLayout {
    tabs: Vec<(RibbonTab, Rect)>,
    collapse: Option<Rect>,
    search: Option<Rect>,
    body: Option<Rect>,
    groups: Vec<(&'static str, Rect)>,
    /// The caption under each group.
    group_labels: Vec<(&'static str, Rect)>,
    /// The slots of the vertical lines between groups.
    dividers: Vec<Rect>,
    /// The ribbon button with keyboard focus, if any.
    focused: Option<(String, Rect)>,
    items: Vec<(String, Rect)>,
    body_scroll: Option<RibbonScroll>,
    /// Search match navigation: next, then previous.
    search_nav: Vec<Rect>,
    /// Entries of the open House Filter menu.
    house_menu: Vec<(String, Rect)>,
    portraits_setting: Option<Rect>,
}

/// Where the status bar drew its parts in the last frame, for tests.
#[cfg(test)]
#[derive(Debug, Default, Clone, Copy)]
struct StatusLayout {
    status: Option<Rect>,
    warnings: Option<Rect>,
    hint: Option<Rect>,
}

/// The status bar's keyboard and mouse hint: the full text, then a shorter
/// one for narrow windows. Neither is shown when it would leave the status
/// message less than [`STATUS_MIN_WIDTH`].
const STATUS_HINTS: [&str; 2] = [
    "Drag to pan · Ctrl/Cmd+scroll to zoom · click canvas, then \
     Tab/arrows to move, +/−/0 to zoom, Delete to remove",
    "Ctrl/Cmd+scroll to zoom · Tab/arrows to move",
];

/// Width the status message keeps before the hint gives way.
const STATUS_MIN_WIDTH: f32 = 280.0;

/// Picks the longest hint that leaves the status message at least
/// [`STATUS_MIN_WIDTH`] of `available` (after the warnings button), and
/// the width left for the message. `hint_width` measures a hint's text.
fn status_bar_split(
    available: f32,
    warnings_width: f32,
    spacing: f32,
    hint_width: impl Fn(&str) -> f32,
) -> (Option<&'static str>, f32) {
    let rest = (available - warnings_width).max(0.0);
    for hint in STATUS_HINTS {
        let left = rest - hint_width(hint) - spacing;
        if left >= STATUS_MIN_WIDTH {
            return (Some(hint), left);
        }
    }
    (None, rest)
}

/// The ribbon body's horizontal scroll area in the last frame, for tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct RibbonScroll {
    viewport: Rect,
    content_width: f32,
    offset: f32,
}

/// Where the Modules… dialog drew its switches in the last frame.
#[cfg(test)]
#[derive(Debug, Default, Clone)]
struct ModulesLayout {
    toggles: Vec<(&'static str, Rect)>,
}

/// Where the Data Packs… dialog drew its controls in the last frame.
#[cfg(test)]
#[derive(Debug, Default, Clone)]
struct PacksLayout {
    toggles: Vec<(String, Rect)>,
    removes: Vec<(String, Rect)>,
    /// Status line of each pack.
    statuses: Vec<(String, String)>,
    /// Place-data line of each enabled gazetteer pack.
    gazetteer: Vec<(String, String)>,
    install: Option<Rect>,
    choose_dir: Option<Rect>,
    confirm_remove: Option<Rect>,
    done: Option<Rect>,
    /// The visible part of the dialog's scroll area.
    viewport: Option<Rect>,
}

/// Where the canvas drew its overlays in the last frame, for tests.
#[cfg(test)]
#[derive(Debug, Default, Clone)]
struct CanvasLayout {
    canvas: Option<Rect>,
    minimap: Option<Rect>,
    /// The part of the tree the canvas shows, drawn in the minimap.
    minimap_view: Option<Rect>,
    badges: Vec<(PersonId, Rect)>,
    show_all: Option<Rect>,
    /// House accent bars drawn: person, screen rect, colour.
    house_bars: Vec<(PersonId, Rect, Color32)>,
    /// Ruler crowns drawn: person and the crown's screen bounds.
    crowns: Vec<(PersonId, Rect)>,
    /// Home Person stars drawn.
    home_stars: Vec<PersonId>,
    portraits: Vec<(PersonId, Rect)>,
    portrait_card_text: Vec<(PersonId, Rect)>,
    /// Cards outlined by the Succession highlight.
    succession_cards: Vec<PersonId>,
    /// Connector segments of the Succession highlight.
    succession_segments: usize,
    /// Subtitle ("title · house") lines drawn: person, text, screen rect.
    subtitles: Vec<(PersonId, String, Rect)>,
    /// Cards painted this frame (everything else was viewport-culled).
    painted_cards: Vec<PersonId>,
    /// Partner connectors and parent→child junctions painted this frame.
    painted_partner_links: usize,
    painted_junctions: usize,
}

/// Width of the ribbon search field: wide enough for its hint text.
const SEARCH_WIDTH: f32 = 240.0;
/// Narrowest the search field gets when the tab bar runs out of room.
const SEARCH_MIN_WIDTH: f32 = 96.0;
const SEARCH_HINT: &str = "Search people… (Ctrl/Cmd+F)";

/// Cache key for link candidates: (revision, selected, kind, query).
type LinkCacheKey = (u64, PersonId, LinkKind, String);

/// Height of the scrollable link-candidate list in the inspector.
const LINK_LIST_HEIGHT: f32 = 200.0;

pub struct LineageApp {
    doc: TreeDocument,
    portrait_store: PortraitStore,
    thumbnails: ThumbnailCache,
    show_portraits: bool,
    #[cfg(test)]
    portrait_controls: Vec<(&'static str, Rect, Rect)>,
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
    /// Bumped whenever the document changes outside inspector typing
    /// (undo, redo, replacement); with the selection it keys the egui
    /// text-undo state, which is cleared whenever the key changes so text
    /// undo can never resurrect text that History has since replaced.
    text_undo_epoch: u64,
    text_undo_seen: Option<(PersonId, u64)>,
    title_shown: String,

    selected: Option<PersonId>,
    camera: Camera,
    fit_requested: bool,
    center_requested: Option<PersonId>,
    focus_name: bool,
    /// Whether the inspector's "Name parts" section is expanded.
    name_parts_open: bool,
    focus_search: bool,
    /// Person to scroll into view without changing zoom.
    reveal_requested: Option<PersonId>,

    search: String,
    search_results: Vec<PersonId>,
    search_index: usize,

    status: String,
    /// Warnings from the last GEDCOM import, shown in the status bar until
    /// the document is replaced.
    import_warnings: Vec<String>,
    /// Notes from the last GEDCOM export about values other programs will
    /// read in a normalised form.
    export_notes: Vec<String>,
    /// Whether the warnings panel is open.
    show_warnings: bool,
    /// The GEDCOM file the current tree was imported from, kept only so
    /// Save As can refuse to overwrite it with a .lineage file.
    import_source: Option<PathBuf>,
    add_choice: Option<AddChoice>,
    error: Option<String>,
    confirm_delete: Option<PersonId>,
    confirm_discard: Option<PendingAction>,
    /// Offer to open the backup of a damaged `.lineage` file.
    confirm_recover: Option<PendingRecovery>,
    allow_close: bool,

    link_kind: LinkKind,
    link_query: String,
    /// Bumped on every document change; keys the candidate cache.
    revision: u64,
    /// (revision, selected, kind, query) -> valid link candidates.
    link_cache: Option<(LinkCacheKey, Vec<PersonId>)>,
    /// (revision, distinct places) for place autocomplete.
    places_cache: Option<(u64, TreePlaces)>,
    /// Enabled gazetteer packs, loaded on the first place query (or when
    /// the Data Packs… dialog shows them) and reloaded when they change.
    gazetteer: GazetteerCache,
    /// Suggestion memo of the current (tree places, place index) pair.
    place_memo: Option<(TreePlaces, Arc<PlaceIndex>, Arc<Mutex<PlaceMemo>>)>,
    /// The gazetteer load whose pack errors were last reported.
    gazetteer_reported: Option<Arc<GazetteerLoad>>,
    /// Normalise a place field's text when it loses focus after an edit.
    auto_format_places: bool,

    theme: Theme,
    /// Theme last pushed to egui, so it is applied only on change.
    theme_applied: Option<Theme>,
    show_about: bool,
    /// App icon texture for the About dialog, uploaded on first use.
    about_icon: Option<egui::TextureHandle>,
    /// Canvas zoom factor requested from the menu, applied around the
    /// canvas centre on the next frame.
    zoom_requested: Option<f32>,
    /// The open "Find Duplicates" panel, if any.
    duplicates: Option<DuplicatesPanel>,
    /// Id of the latest duplicate scan request.
    duplicate_request: u64,
    /// The one duplicate scan thread, if running. Kept here rather than in
    /// the panel so that closing and reopening the panel waits for it: at
    /// most one scan thread ever runs.
    duplicate_worker: Option<ScanWorker>,
    /// Makes starting a scan thread fail, to test the error path.
    #[cfg(test)]
    fail_duplicate_spawn: bool,
    /// Candidate pairs `(a, b)` hidden for this session; cleared when the
    /// document is replaced (New, Open, Import) and on undo / redo, which
    /// may hand a person's id to someone else.
    dismissed_duplicates: BTreeSet<(PersonId, PersonId)>,
    /// The open "Merge People" dialog, if any.
    merge: Option<MergeDialog>,
    /// The open "Find Relationship" window, if any. Its active path is
    /// highlighted on the canvas while it is open.
    relationship: Option<RelationshipPanel>,
    /// The open "Validate Tree" diagnostics window, if any.
    validation: Option<ValidationPanel>,
    /// The open "Timeline" lifespan window, if any.
    timeline: Option<TimelinePanel>,
    /// Frame the highlighted relationship path on the next canvas frame.
    fit_path_requested: bool,
    /// Active ribbon tab and whether its body is collapsed.
    ribbon: Ribbon,
    #[cfg(test)]
    ribbon_layout: RibbonLayout,
    #[cfg(test)]
    status_layout: StatusLayout,
    /// Branch of the tree the canvas shows. A view setting: never part of
    /// the document or its undo history.
    focus: BranchFocus,
    /// People whose descendants are folded away on the canvas.
    collapsed: BTreeSet<PersonId>,
    /// Who the canvas shows for `focus` and `collapsed`; recomputed with
    /// the layout.
    view: TreeView,
    /// Show only one house (and the partners of its members). A view
    /// setting like `focus`: never part of the document or its history.
    house_filter: Option<String>,
    /// Highlight rulers and the succession links between them.
    succession: bool,
    /// Distinct houses of the tree for the House field and filter,
    /// recomputed only after a change.
    houses_cache: Option<(u64, Arc<Vec<String>>)>,
    /// Succession people and parent → child links, recomputed only after
    /// a change.
    succession_cache: Option<(u64, Arc<SuccessionHighlight>)>,
    /// Whether the overview map sits in the canvas corner.
    show_minimap: bool,
    /// Every optional module this build knows.
    module_registry: ModuleRegistry,
    /// The enabled optional modules (an app preference, never stored in
    /// a tree).
    modules: ModuleSet,
    /// Stored module ids this build does not know, kept so that saving
    /// preferences does not drop a newer version's choices.
    unknown_modules: Vec<String>,
    /// The Modules… dialog is open.
    show_modules: bool,
    /// Installed data packs and the enabled set (an app preference, never
    /// stored in a tree).
    packs: PackManager,
    /// Default data pack folder (set at start-up from the app data
    /// folder; `None` in tests and on platforms without one).
    default_pack_dir: Option<PathBuf>,
    /// A data pack folder the user chose instead of the default.
    custom_pack_dir: Option<PathBuf>,
    /// The Data Packs… dialog is open.
    show_packs: bool,
    /// The open tree is the fictional sample: an unsaved buffer with no
    /// file behind it, so Save asks where to save and never overwrites one.
    sample_tree: bool,
    /// The first-run welcome card was dismissed; the plain empty prompt
    /// shows instead until a tree is opened or made.
    welcome_dismissed: bool,
    /// The Home Person relationship line shown in the inspector, cached by
    /// [`HomeRelationKey`]; `None` text when there is no recorded relation.
    home_relation: Option<(HomeRelationKey, Option<String>)>,
    /// Welcome card buttons drawn in the last frame, for tests.
    #[cfg(test)]
    welcome_buttons: Vec<(WelcomeAction, Rect)>,
    /// Where the welcome card frame was drawn in the last frame, for tests.
    #[cfg(test)]
    welcome_card_rect: Option<Rect>,
    /// Where the inspector drew the Home Person toggle, for tests.
    #[cfg(test)]
    home_toggle: Option<Rect>,
    /// The Export Private Copy… dialog, while it is open.
    privacy_export: Option<PrivacyExportDialog>,
    /// Outcome of the last data pack action, shown in the dialog.
    pack_message: Option<String>,
    /// Pack the Data Packs… dialog asks to confirm removing.
    confirm_pack_remove: Option<String>,
    /// World point the camera glides to (a minimap click).
    pan_target: Option<Pos2>,
    #[cfg(test)]
    canvas_layout: CanvasLayout,
    /// Where the inspector drew the "Ruler / Succession" box, for tests.
    #[cfg(test)]
    ruler_checkbox: Option<Rect>,
    /// Where the inspector drew the "Sex / Gender" dropdown and, while it
    /// is open, each of its options, for tests.
    #[cfg(test)]
    sex_combo: Option<(Rect, Vec<(lineage_core::Sex, Rect)>)>,
    #[cfg(test)]
    modules_layout: ModulesLayout,
    #[cfg(test)]
    packs_layout: PacksLayout,
    #[cfg(target_os = "macos")]
    native_menu: Option<crate::menu::NativeMenu>,
}

impl LineageApp {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let registry = ModuleRegistry::builtin();
        let mut app = Self {
            doc: TreeDocument::new(),
            portrait_store: PortraitStore::default(),
            thumbnails: ThumbnailCache::default(),
            show_portraits: true,
            #[cfg(test)]
            portrait_controls: Vec::new(),
            layout: TreeLayout::default(),
            engine: TreeLayoutEngine::default(),
            layout_dirty: true,
            path: None,
            history: History::default(),
            text_edit: None,
            text_focus: None,
            text_undo_epoch: 0,
            text_undo_seen: None,
            title_shown: String::new(),
            selected: None,
            camera: Camera::default(),
            fit_requested: true,
            center_requested: None,
            focus_name: false,
            name_parts_open: false,
            focus_search: false,
            reveal_requested: None,
            search: String::new(),
            search_results: Vec::new(),
            search_index: 0,
            status: "Ready".into(),
            import_warnings: Vec::new(),
            export_notes: Vec::new(),
            show_warnings: false,
            import_source: None,
            add_choice: None,
            error: None,
            confirm_delete: None,
            confirm_discard: None,
            confirm_recover: None,
            allow_close: false,
            link_kind: LinkKind::Parent,
            link_query: String::new(),
            revision: 0,
            link_cache: None,
            places_cache: None,
            gazetteer: GazetteerCache::new(),
            place_memo: None,
            gazetteer_reported: None,
            auto_format_places: true,
            theme: Theme::default(),
            theme_applied: None,
            show_about: false,
            about_icon: None,
            zoom_requested: None,
            duplicates: None,
            duplicate_request: 0,
            duplicate_worker: None,
            #[cfg(test)]
            fail_duplicate_spawn: false,
            dismissed_duplicates: BTreeSet::new(),
            merge: None,
            relationship: None,
            validation: None,
            timeline: None,
            fit_path_requested: false,
            ribbon: Ribbon::default(),
            #[cfg(test)]
            ribbon_layout: RibbonLayout::default(),
            #[cfg(test)]
            status_layout: StatusLayout::default(),
            focus: BranchFocus::All,
            collapsed: BTreeSet::new(),
            view: TreeView::default(),
            house_filter: None,
            succession: false,
            houses_cache: None,
            succession_cache: None,
            show_minimap: true,
            modules: registry.defaults().set,
            module_registry: registry,
            unknown_modules: Vec::new(),
            show_modules: false,
            packs: PackManager::new(PackStore::new(PathBuf::new()), lineage_core::APP_VERSION),
            default_pack_dir: None,
            custom_pack_dir: None,
            show_packs: false,
            sample_tree: false,
            welcome_dismissed: false,
            home_relation: None,
            #[cfg(test)]
            welcome_buttons: Vec::new(),
            #[cfg(test)]
            welcome_card_rect: None,
            #[cfg(test)]
            home_toggle: None,
            privacy_export: None,
            pack_message: None,
            confirm_pack_remove: None,
            pan_target: None,
            #[cfg(test)]
            canvas_layout: CanvasLayout::default(),
            #[cfg(test)]
            ruler_checkbox: None,
            #[cfg(test)]
            sex_combo: None,
            #[cfg(test)]
            modules_layout: ModulesLayout::default(),
            #[cfg(test)]
            packs_layout: PacksLayout::default(),
            #[cfg(target_os = "macos")]
            native_menu: None,
        };
        if let Some(path) = initial {
            app.open_startup_path(&path);
        }
        app
    }

    /// Opens a path given on the command line or by a desktop launcher:
    /// GEDCOM files (`.ged`, `.gedcom`) are imported, anything else is
    /// loaded as a `.lineage` tree.
    fn open_startup_path(&mut self, path: &Path) {
        if is_gedcom_path(path) {
            self.import_path(path);
        } else {
            self.open_path(path);
        }
    }

    // ----- document lifecycle -------------------------------------------

    fn replace_document(&mut self, doc: TreeDocument, path: Option<PathBuf>) {
        self.revision += 1;
        self.doc = doc;
        self.portrait_store = PortraitStore::new(path.as_deref());
        self.thumbnails.clear();
        self.path = path;
        self.sample_tree = false;
        // A new or opened tree shows the welcome card again while empty.
        self.welcome_dismissed = false;
        self.history.reset();
        self.text_edit = None;
        self.text_focus = None;
        self.selected = None;
        self.layout_dirty = true;
        self.fit_requested = true;
        self.confirm_delete = None;
        self.add_choice = None;
        self.import_warnings.clear();
        self.export_notes.clear();
        self.show_warnings = false;
        self.import_source = None;
        self.text_undo_epoch += 1;
        self.focus = BranchFocus::All;
        self.collapsed.clear();
        self.house_filter = None;
        self.pan_target = None;
        self.reset_duplicates();
        self.reset_relationship();
        self.reset_timeline();
        self.merge = None;
        self.refresh_search();
    }

    fn new_document(&mut self) {
        self.replace_document(TreeDocument::new(), None);
        self.status = "New tree".into();
    }

    /// Opens the fictional sample tree as an unsaved buffer. It has no file,
    /// so Save asks where to save and a user's file is never written over.
    fn explore_sample(&mut self) {
        self.replace_document(lineage_core::sample_tree(), None);
        self.sample_tree = true;
        self.status = "Opened the sample tree (unsaved). Save As… keeps a copy; nothing is \
                       written to a file until you choose one."
            .into();
    }

    /// Runs a button of the welcome card.
    fn apply_welcome(&mut self, action: WelcomeAction) {
        match action {
            WelcomeAction::AddFirstPerson => self.add_unconnected(),
            WelcomeAction::Open => self.request(PendingAction::Open),
            WelcomeAction::ImportGedcom => self.request(PendingAction::ImportGedcom),
            WelcomeAction::ExploreSample => self.request(PendingAction::ExploreSample),
            WelcomeAction::Dismiss => self.welcome_dismissed = true,
        }
    }

    /// The first-run card on an empty canvas: the ways to start a tree, and
    /// a compact keyboard hint. Returns the button clicked this frame.
    fn welcome_card(
        &mut self,
        ui: &mut egui::Ui,
        canvas: Rect,
        pal: &Palette,
    ) -> Option<WelcomeAction> {
        let size = vec2(
            (canvas.width() - 24.0).clamp(0.0, 360.0),
            (canvas.height() - 24.0).clamp(0.0, 330.0),
        );
        let card = Rect::from_center_size(canvas.center(), size);
        #[cfg(test)]
        {
            self.welcome_card_rect = Some(card);
        }
        ui.painter().rect(
            card,
            CornerRadius::same(10),
            pal.card_fill,
            Stroke::new(1.0, pal.card_border),
            StrokeKind::Inside,
        );

        let mut clicked = None;
        // The dismiss button is pinned to the corner, above the body.
        let dismiss = Rect::from_min_size(card.right_top() + vec2(-30.0, 8.0), vec2(22.0, 22.0));
        if ui.put(dismiss, egui::Button::new("✕")).clicked() {
            clicked = Some(WelcomeAction::Dismiss);
        }
        #[cfg(test)]
        self.welcome_buttons.push((WelcomeAction::Dismiss, dismiss));

        // Everything else flows top to bottom inside the card. A card too
        // short for its contents scrolls instead of spilling past its frame.
        let body = Rect::from_min_max(card.min + vec2(16.0, 36.0), card.max - vec2(16.0, 8.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("welcome_card")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Welcome to Lineage")
                                .size(20.0)
                                .color(pal.text),
                        );
                        ui.label(
                            egui::RichText::new("Start a family tree, or explore a fictional one.")
                                .size(13.0)
                                .color(pal.weak_text),
                        );
                    });
                    ui.add_space(10.0);
                    // Two columns that fill the body; narrower cards shrink
                    // the buttons rather than overflow.
                    let width =
                        ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0).min(160.0);
                    for pair in WELCOME_BUTTONS.chunks(2) {
                        ui.horizontal(|ui| {
                            for &(action, label) in pair {
                                let r = ui.add_sized([width, 28.0], egui::Button::new(label));
                                if r.clicked() {
                                    clicked = Some(action);
                                }
                                #[cfg(test)]
                                self.welcome_buttons.push((action, r.rect));
                            }
                        });
                        ui.add_space(4.0);
                    }
                    ui.add_space(8.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("Quick Help / Shortcuts")
                                .size(12.0)
                                .color(pal.text),
                        );
                        for line in [
                            "Ctrl/Cmd+N new · Ctrl/Cmd+O open · Ctrl/Cmd+S save",
                            "Ctrl/Cmd+Z undo · Shift+Ctrl/Cmd+Z redo · Ctrl/Cmd+0 fit all",
                        ] {
                            ui.label(egui::RichText::new(line).size(11.5).color(pal.weak_text));
                        }
                    });
                });
        });
        clicked
    }

    /// A strip across the top of the canvas marking the open sample tree as
    /// an unsaved buffer, with a Save As… button.
    fn sample_banner(&mut self, ui: &mut egui::Ui, canvas: Rect, pal: &Palette) {
        let width = (canvas.width() - 24.0).clamp(0.0, 360.0);
        let strip = Rect::from_min_size(
            pos2(canvas.center().x - width / 2.0, canvas.top() + 10.0),
            vec2(width, 30.0),
        );
        ui.painter().rect(
            strip,
            CornerRadius::same(6),
            pal.card_fill,
            Stroke::new(1.0, pal.card_border),
            StrokeKind::Inside,
        );
        ui.painter().text(
            strip.left_center() + vec2(10.0, 0.0),
            Align2::LEFT_CENTER,
            lineage_core::SAMPLE_TITLE,
            FontId::proportional(12.5),
            pal.text,
        );
        let button =
            Rect::from_center_size(strip.right_center() - vec2(56.0, 0.0), vec2(92.0, 22.0));
        if ui.put(button, egui::Button::new("Save As…")).clicked() {
            self.save_as();
        }
    }

    /// Folder of the open tree, else of the GEDCOM it was imported from.
    fn current_dir(&self) -> Option<&Path> {
        self.path
            .as_deref()
            .or(self.import_source.as_deref())
            .and_then(Path::parent)
    }

    fn file_dialog(&self) -> rfd::FileDialog {
        let mut d = rfd::FileDialog::new().add_filter("Lineage tree", &[FILE_EXTENSION]);
        if let Some(dir) = self.current_dir() {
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
        match lineage_core::load_with_report(path) {
            Ok((doc, report)) => {
                let n = doc.len();
                self.replace_document(doc, Some(path.to_path_buf()));
                self.status = format!("Opened {} ({n} people)", display_file(path));
                if report.migrated() {
                    // The file is only upgraded on disk when it is saved,
                    // and the original is kept beside it then: in the
                    // versioned copy, unless an earlier one already exists
                    // (never replaced), in which case only `.bak` holds it.
                    let versioned =
                        lineage_core::pre_migration_backup_path(path, report.source_version);
                    let kept = if versioned.exists() {
                        format!(
                            "{} (the existing {} is left unchanged)",
                            display_file(&lineage_core::backup_path(path)),
                            display_file(&versioned)
                        )
                    } else {
                        display_file(&versioned)
                    };
                    self.status.push_str(&format!(
                        ". Older file format (version {}): saving upgrades it to version {} \
                         and keeps the original as {kept}",
                        report.source_version, report.target_version,
                    ));
                }
            }
            Err(e) => match lineage_core::recover_from_backup(path, &e) {
                // A damaged file with a good backup: ask before opening it.
                Some(r) => {
                    self.confirm_recover = Some(PendingRecovery {
                        path: path.to_path_buf(),
                        backup: r.backup_path,
                        document: r.document,
                        error: e.to_string(),
                    });
                }
                None => self.error = Some(format!("Could not open {}:\n{e}", path.display())),
            },
        }
    }

    /// Opens the pending backup in place of its damaged file. The tree keeps
    /// the damaged file's path, so saving repairs it, and counts as unsaved
    /// until then. Nothing on disk changes here.
    fn recover_from_backup(&mut self) {
        let Some(r) = self.confirm_recover.take() else {
            return;
        };
        let n = r.document.len();
        self.replace_document(r.document, Some(r.path.clone()));
        self.history.mark_unsaved();
        self.status = format!(
            "Recovered {} from backup {} ({n} people). Save to repair the damaged file.",
            display_file(&r.path),
            display_file(&r.backup)
        );
    }

    /// Declines the pending backup: the damaged file stays closed.
    fn decline_recovery(&mut self) {
        if let Some(r) = self.confirm_recover.take() {
            self.status = format!("Did not open {}", display_file(&r.path));
        }
    }

    fn gedcom_dialog(&self) -> rfd::FileDialog {
        let mut d = rfd::FileDialog::new().add_filter("GEDCOM", &[GEDCOM_EXTENSION, "GED"]);
        if let Some(dir) = self.current_dir() {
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
                self.import_source = Some(path.to_path_buf());
                self.import_warnings = warnings.iter().map(ToString::to_string).collect();
                self.status = format!("Imported {} ({n} people)", display_file(path));
                if !warnings.is_empty() {
                    self.status
                        .push_str(&format!(" with {} warning(s)", warnings.len()));
                    self.show_warnings = true;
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
            Ok(lossy) => {
                self.status = format!("Exported {}", display_file(path));
                if !lossy.is_empty() {
                    self.status.push_str(&format!(
                        "; {} value(s) only round-trip exactly in Lineage",
                        lossy.len()
                    ));
                }
                self.export_notes = lossy;
                true
            }
            Err(e) => {
                self.error = Some(format!("Could not export {}:\n{e}", path.display()));
                false
            }
        }
    }

    /// Asks where to export the whole tree in `format`.
    fn image_export_dialog(&mut self, format: ExportFormat) {
        let stem = self
            .path
            .as_deref()
            .or(self.import_source.as_deref())
            .and_then(Path::file_stem)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Family".into());
        let ext = format.extension();
        let mut dialog = rfd::FileDialog::new()
            .set_title(format!("Export {}", ext.to_ascii_uppercase()))
            .set_file_name(format!("{stem}.{ext}"))
            .add_filter(format.label(), &[ext]);
        if let Some(dir) = self.current_dir() {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.save_file() {
            self.image_export_as(&path, format);
        }
    }

    /// Exports to a path picked for `format`: a name without an extension
    /// gets that format's extension (rfd does not say which filter was
    /// active); an explicit extension is kept and decides the format.
    fn image_export_as(&mut self, path: &Path, format: ExportFormat) -> bool {
        self.image_export_to(&with_export_extension(path, format))
    }

    /// Renders the whole tree to `path` as SVG, PNG or PDF (chosen by the
    /// extension). Like a GEDCOM export this is a copy, not a save: the
    /// document's path and saved state are untouched. Refuses to overwrite
    /// the open `.lineage` file or the GEDCOM the tree was imported from.
    fn image_export_to(&mut self, path: &Path) -> bool {
        let fail = |app: &mut Self, why: &str| {
            app.status = format!("Export failed: {}", display_file(path));
            app.error = Some(format!("Could not export {}:\n{why}", path.display()));
            false
        };
        if self.path.as_deref().is_some_and(|cur| same_file(path, cur)) {
            return fail(
                self,
                "that is the open tree's .lineage file. \
                 Choose a different file name for the image.",
            );
        }
        if self
            .import_source
            .as_deref()
            .is_some_and(|src| same_file(path, src))
        {
            return fail(
                self,
                "that is the GEDCOM file this tree was imported from. \
                 Choose a different file name for the image.",
            );
        }
        let opts = ExportOptions {
            card: self.card_features(),
        };
        match lineage_core::save_tree_export_with(&self.doc, path, opts) {
            Ok(format) => {
                let n = self.doc.len();
                self.status = format!(
                    "Exported {} ({}, {n} {})",
                    display_file(path),
                    format.label(),
                    if n == 1 { "person" } else { "people" }
                );
                if format != ExportFormat::Svg {
                    let missing = lineage_core::missing_glyphs_with(&self.doc, opts);
                    if !missing.is_empty() {
                        let sample: String = missing.iter().take(8).collect();
                        self.status.push_str(&format!(
                            "; no installed font has {} character(s) ({sample}), \
                             shown as boxes",
                            missing.len()
                        ));
                    }
                }
                true
            }
            Err(e) => fail(self, &e.to_string()),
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
            .or_else(|| {
                let stem = self.import_source.as_deref()?.file_stem()?;
                Some(format!("{}.{FILE_EXTENSION}", stem.to_string_lossy()))
            })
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
        if self
            .import_source
            .as_deref()
            .is_some_and(|src| same_file(path, src))
        {
            self.error = Some(format!(
                "Could not save {}:\nthat is the GEDCOM file this tree was imported from. \
                 Saving would replace it with a .lineage file; choose a different name \
                 (or use Export GEDCOM… for a GEDCOM copy).",
                path.display()
            ));
            return false;
        }
        // Close any typing session (auto-formatting a place or date field inside its
        // step) before writing, so the file holds what the inspector will
        // show and later keystrokes start a new step that marks the
        // document modified again.
        self.end_text_edit_on_blur();
        match self.portrait_store.save(&mut self.doc, path) {
            Ok((report, remap)) => {
                self.history.remap_portraits(&remap);
                if self.path.as_deref() != Some(path) || remap.iter().any(|(from, to)| from != to) {
                    self.thumbnails.clear();
                }
                self.path = Some(path.to_path_buf());
                // The sample is now a real file the user chose: no longer a
                // disposable buffer.
                self.sample_tree = false;
                self.history.mark_saved();
                self.status = format!("Saved {}", display_file(path));
                if let Some(from) = report.upgraded_from {
                    // Name the file that really holds the overwritten
                    // original: the versioned copy only if this save wrote
                    // it; an older one is never replaced, so then only the
                    // ordinary backup has it.
                    let kept = match (&report.pre_migration_backup, &report.backup) {
                        (Some(versioned), _) if report.pre_migration_backup_created => {
                            display_file(versioned)
                        }
                        (Some(versioned), Some(bak)) => format!(
                            "{} (the existing {} was left unchanged)",
                            display_file(bak),
                            display_file(versioned)
                        ),
                        (_, Some(bak)) => display_file(bak),
                        (_, None) => display_file(&lineage_core::backup_path(path)),
                    };
                    self.status.push_str(&format!(
                        ", upgraded from file format version {from} to {}; the original is \
                         kept as {kept}",
                        lineage_core::FORMAT_VERSION,
                    ));
                }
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
        // Flush the typing session first (formatting a place or date field) so a
        // no-op session can't fake unsaved changes.
        self.end_text_edit_on_blur();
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
            PendingAction::ExploreSample => self.explore_sample(),
            PendingAction::Quit => self.allow_close = true,
        }
    }

    // ----- theme and menu bar --------------------------------------------

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    fn toggle_theme(&mut self) {
        self.theme = self.theme.toggled();
        self.status = format!("{} theme", self.theme.label());
    }

    pub fn set_auto_format_places(&mut self, on: bool) {
        self.auto_format_places = on;
    }

    pub fn set_show_portraits(&mut self, on: bool) {
        self.show_portraits = on;
    }

    pub fn set_show_minimap(&mut self, on: bool) {
        self.show_minimap = on;
    }

    // ----- optional modules ---------------------------------------------

    /// Applies the module preference stored under [`MODULES_KEY`]. Unknown
    /// ids are kept aside (and written back on save); modules that can not
    /// be enabled are skipped. Never fails.
    pub fn set_enabled_modules_from_storage(&mut self, stored: &str) {
        let res = self.module_registry.resolve(stored.split(','));
        self.apply_modules(res.set);
        self.unknown_modules = res.unknown;
    }

    /// The value persisted under [`MODULES_KEY`].
    pub fn enabled_modules_for_storage(&self) -> String {
        let mut ids: Vec<&str> = self.modules.ids();
        ids.extend(self.unknown_modules.iter().map(String::as_str));
        ids.sort_unstable();
        ids.dedup();
        ids.join(",")
    }

    /// Turns an optional module (and its dependencies, or its dependents
    /// when turning off) on or off.
    fn set_module_enabled(&mut self, id: &str, on: bool) {
        let mut set = self.modules.clone();
        let name = self
            .module_registry
            .get(id)
            .map_or(id.to_owned(), |d| d.name.to_owned());
        if on {
            match self.module_registry.enable(&mut set, id) {
                Ok(added) if added.is_empty() => return,
                Ok(_) => self.status = format!("{name} module enabled"),
                Err(e) => {
                    self.status = format!("Could not enable {name}: {e}");
                    return;
                }
            }
        } else {
            if self.module_registry.disable(&mut set, id).is_empty() {
                return;
            }
            self.status = format!("{name} module disabled");
        }
        self.apply_modules(set);
    }

    /// Switches to `set`, leaving no view state behind that belongs to a
    /// module that is now off (so nothing hidden keeps filtering or
    /// highlighting the canvas). The document is never touched.
    fn apply_modules(&mut self, set: ModuleSet) {
        self.modules = set;
        if !self.modules.has(dynasty::HOUSE_FILTER) && self.house_filter.is_some() {
            self.house_filter = None;
            self.layout_dirty = true;
            self.fit_requested = true;
            self.pan_target = None;
        }
        if !self.modules.has(dynasty::SUCCESSION) {
            self.succession = false;
        }
    }

    // ----- data packs -----------------------------------------------------

    /// Sets the default data pack folder (normally `packs` in the app data
    /// folder). Takes effect unless the user chose another folder.
    pub fn set_default_pack_dir(&mut self, dir: Option<PathBuf>) {
        self.default_pack_dir = dir;
        self.reopen_pack_store();
    }

    /// The data pack folder in use, if there is one.
    pub fn pack_dir(&self) -> Option<&Path> {
        self.custom_pack_dir
            .as_deref()
            .or(self.default_pack_dir.as_deref())
    }

    /// Applies the folder stored under [`PACK_DIR_KEY`] (empty: default).
    pub fn set_pack_dir_from_storage(&mut self, stored: &str) {
        let stored = stored.trim();
        self.custom_pack_dir = (!stored.is_empty()).then(|| PathBuf::from(stored));
        self.reopen_pack_store();
    }

    /// The value persisted under [`PACK_DIR_KEY`].
    pub fn pack_dir_for_storage(&self) -> String {
        self.custom_pack_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Applies the enabled pack ids stored under [`PACKS_KEY`]. Ids of
    /// packs that are not installed are kept (and written back on save).
    pub fn set_enabled_packs_from_storage(&mut self, stored: &str) {
        self.packs.set_enabled_from_storage(stored);
    }

    /// The value persisted under [`PACKS_KEY`].
    pub fn enabled_packs_for_storage(&self) -> String {
        self.packs.enabled_for_storage()
    }

    /// Uses another data pack folder (`None`: the default), keeping the
    /// enabled set.
    fn set_custom_pack_dir(&mut self, dir: Option<PathBuf>) {
        self.custom_pack_dir = dir;
        self.reopen_pack_store();
        self.refresh_packs();
        self.pack_message = Some(match self.pack_dir() {
            Some(d) => format!("Data packs folder: {}", d.display()),
            None => "No data packs folder".to_owned(),
        });
    }

    /// Points the pack manager at [`Self::pack_dir`] without scanning it.
    fn reopen_pack_store(&mut self) {
        let enabled = self.packs.enabled_for_storage();
        let root = self.pack_dir().map(Path::to_path_buf).unwrap_or_default();
        if self.packs.store().root() == root {
            return;
        }
        self.packs = PackManager::new(PackStore::new(root), lineage_core::APP_VERSION);
        self.packs.set_enabled_from_storage(&enabled);
    }

    /// Re-scans (and re-verifies) the data pack folder. Only reads the
    /// local folder; never touches the network.
    pub fn refresh_packs(&mut self) {
        if self.pack_dir().is_none() {
            return;
        }
        let result = self
            .packs
            .store()
            .recover()
            .and_then(|_| self.packs.refresh());
        // Re-read gazetteer packs on next use: files may have been repaired
        // without any manifest change.
        self.gazetteer.invalidate();
        if let Err(e) = result {
            self.pack_message = Some(format!("Could not read the data packs folder: {e}"));
        }
    }

    /// Installs (or updates) the data pack in the local folder `src`.
    fn install_pack_from(&mut self, src: &Path) {
        if self.pack_dir().is_none() {
            self.pack_message = Some("Choose a data packs folder first".to_owned());
            return;
        }
        let msg = match self.packs.install_from_dir(src) {
            Ok(r) => match r.replaced_version {
                Some(old) => format!(
                    "Updated “{}” from {old} to {}",
                    r.manifest.name, r.manifest.version
                ),
                None => format!("Installed “{}” {}", r.manifest.name, r.manifest.version),
            },
            Err(e) => format!("Could not install the pack: {e}"),
        };
        self.status = msg.clone();
        self.pack_message = Some(msg);
    }

    /// Enables (with its dependencies) or disables (with its dependents)
    /// an installed data pack.
    fn set_pack_enabled(&mut self, id: &str, on: bool) {
        let name = self
            .packs
            .get(id)
            .and_then(|p| p.manifest.as_ref())
            .map_or(id.to_owned(), |m| m.name.clone());
        let msg = if on {
            match self.packs.enable(id) {
                Ok(added) if added.len() > 1 => format!(
                    "Enabled {name} (and {})",
                    added[..added.len() - 1].join(", ")
                ),
                Ok(_) => format!("Enabled {name}"),
                Err(e) => format!("Could not enable {name}: {e}"),
            }
        } else {
            let off = self.packs.disable(id);
            if off.len() > 1 {
                format!(
                    "Disabled {name} (and {})",
                    off.iter()
                        .filter(|o| *o != id)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                format!("Disabled {name}")
            }
        };
        self.pack_message = Some(msg);
    }

    /// Deletes an installed data pack (disabling it and its dependents).
    fn remove_pack(&mut self, id: &str) {
        self.confirm_pack_remove = None;
        let msg = match self.packs.remove(id) {
            Ok(_) => format!("Removed “{id}”"),
            Err(e) => format!("Could not remove “{id}”: {e}"),
        };
        self.status = msg.clone();
        self.pack_message = Some(msg);
    }

    fn open_packs_dialog(&mut self) {
        self.show_packs = true;
        self.confirm_pack_remove = None;
        self.pack_message = None;
        self.refresh_packs();
    }

    /// Card decorations of the enabled modules.
    fn card_features(&self) -> CardFeatures {
        CardFeatures::from_modules(&self.modules)
    }

    fn toggle_minimap(&mut self) {
        self.show_minimap = !self.show_minimap;
        self.status = if self.show_minimap {
            "Minimap shown".into()
        } else {
            "Minimap hidden".into()
        };
    }

    fn toggle_auto_format_places(&mut self) {
        self.auto_format_places = !self.auto_format_places;
        self.status = format!(
            "Auto-format places and dates {}",
            if self.auto_format_places { "on" } else { "off" }
        );
    }

    fn palette(&self) -> &'static Palette {
        self.theme.palette()
    }

    /// Installs the native macOS menu bar; call once from eframe's app
    /// creator. On failure the in-window ribbon still offers every command.
    #[cfg(target_os = "macos")]
    pub fn install_native_menu(&mut self, ctx: &egui::Context) {
        match crate::menu::NativeMenu::install(ctx) {
            Ok(menu) => self.native_menu = Some(menu),
            Err(e) => self.status = format!("Menu bar unavailable: {e}"),
        }
    }

    /// Menu actions chosen since the last frame.
    fn poll_menu(&mut self) -> Vec<MenuAction> {
        #[cfg(target_os = "macos")]
        if let Some(menu) = &self.native_menu {
            return menu.poll();
        }
        Vec::new()
    }

    /// Keeps native menu item state (Undo/Redo enabled) in sync.
    fn sync_menu(&mut self, _ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        {
            // A focused text field keeps Undo/Redo for its own text undo.
            let text = _ctx.text_edit_focused();
            let (undo, redo) = (
                text || self.history.can_undo(),
                text || self.history.can_redo(),
            );
            if let Some(menu) = &mut self.native_menu {
                menu.set_undo_redo(undo, redo);
                menu.set_auto_format_places(self.auto_format_places);
                menu.set_minimap(self.show_minimap);
                menu.set_portraits(self.show_portraits);
            }
        }
    }

    /// Runs a menu-bar command. Called at the start of a frame, before any
    /// widget runs. Ignored while a modal dialog is open, like shortcuts.
    pub(crate) fn dispatch(&mut self, ctx: &egui::Context, action: MenuAction) {
        if self.modal_open() {
            return;
        }
        match action {
            MenuAction::About => self.show_about = true,
            MenuAction::Quit => {
                self.request(PendingAction::Quit);
                if self.allow_close {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            MenuAction::New => self.request(PendingAction::New),
            MenuAction::Open => self.request(PendingAction::Open),
            MenuAction::ExploreSample => self.request(PendingAction::ExploreSample),
            MenuAction::GoToHome => self.go_to_home(),
            MenuAction::Save => {
                self.save();
            }
            MenuAction::SaveAs => {
                self.save_as();
            }
            MenuAction::ImportGedcom => self.request(PendingAction::ImportGedcom),
            MenuAction::ExportGedcom => self.export_dialog(),
            MenuAction::ExportPng => self.image_export_dialog(ExportFormat::Png),
            MenuAction::ExportSvg => self.image_export_dialog(ExportFormat::Svg),
            MenuAction::ExportPdf => self.image_export_dialog(ExportFormat::Pdf),
            MenuAction::ExportPrivate => self.privacy_export = Some(PrivacyExportDialog::new()),
            MenuAction::Undo | MenuAction::Redo if ctx.text_edit_focused() => {
                // The menu's Cmd+Z took the key away from the focused text
                // field: hand it back so the field does its own text undo.
                let modifiers = if action == MenuAction::Redo {
                    Modifiers::COMMAND | Modifiers::SHIFT
                } else {
                    Modifiers::COMMAND
                };
                ctx.input_mut(|i| {
                    i.events.push(egui::Event::Key {
                        key: Key::Z,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    })
                });
            }
            MenuAction::Undo => self.undo(),
            MenuAction::Redo => self.redo(),
            MenuAction::FindDuplicates => self.request_duplicate_scan(),
            MenuAction::FindRelationship => self.open_relationship_finder(),
            MenuAction::ValidateTree => self.open_validation(),
            MenuAction::Timeline => self.open_timeline(),
            MenuAction::FitAll => self.fit_requested = true,
            MenuAction::ZoomIn => self.request_zoom(KEY_ZOOM_STEP),
            MenuAction::ZoomOut => self.request_zoom(1.0 / KEY_ZOOM_STEP),
            MenuAction::ToggleMinimap => self.toggle_minimap(),
            MenuAction::TogglePortraits => self.show_portraits = !self.show_portraits,
            MenuAction::ToggleTheme => self.toggle_theme(),
            MenuAction::ToggleAutoFormatPlaces => self.toggle_auto_format_places(),
            MenuAction::Modules => self.show_modules = true,
            MenuAction::DataPacks => self.open_packs_dialog(),
        }
    }

    // ----- branch focus and collapse ------------------------------------

    /// Recomputes the view and its layout after a document, focus or
    /// collapse change. Only reads the document.
    fn refresh_view(&mut self) {
        if !self.layout_dirty {
            return;
        }
        prune_collapsed(&self.doc, &mut self.collapsed);
        let mut view = TreeView::compute_with_house(
            &self.doc,
            self.focus,
            &self.collapsed,
            self.house_filter.as_deref(),
        );
        if view.anchor_missing {
            self.focus = BranchFocus::All;
            self.status = "The focused person is gone; showing the whole tree".into();
        }
        if view.house_missing {
            if let Some(h) = self.house_filter.take() {
                self.status = format!("No one belongs to {h} any more; showing every house");
            }
            view.house = None;
            view.house_missing = false;
        }
        self.layout = view.layout(&self.doc, &self.engine);
        self.view = view;
        self.layout_dirty = false;
    }

    /// Focuses the canvas on a branch around the selected person.
    fn set_focus_mode(&mut self, mode: FocusMode) {
        let anchor = self.selected.filter(|id| self.doc.contains(*id));
        match (mode, anchor) {
            (FocusMode::All, _) => self.set_focus(BranchFocus::All),
            (mode, Some(a)) => self.set_focus(mode.around(a)),
            (_, None) => self.status = "Select a person to focus on first".into(),
        }
    }

    fn set_focus(&mut self, focus: BranchFocus) {
        let focus = focus.resolve(&self.doc);
        self.focus = focus;
        self.layout_dirty = true;
        self.fit_requested = true;
        self.pan_target = None;
        self.status = match focus.anchor() {
            None => "Showing the whole tree".into(),
            Some(a) => format!(
                "Showing {} of {}",
                focus.label().to_lowercase(),
                self.name_of(a)
            ),
        };
    }

    /// Folds `id`'s descendants away on the canvas, or shows them again.
    fn toggle_collapsed(&mut self, id: PersonId) {
        if !self.doc.contains(id) {
            return;
        }
        self.refresh_view();
        if self.collapsed.remove(&id) {
            self.status = format!("Expanded {}", self.name_of(id));
        } else if self.view.collapsible.contains(&id) {
            self.collapsed.insert(id);
        } else {
            return;
        }
        self.layout_dirty = true;
        self.refresh_view();
        if self.view.is_collapsed(id) {
            let n = self.view.hidden_descendants_of(id);
            let what = if n == 1 { "descendant" } else { "descendants" };
            self.status = format!("Collapsed {} ({n} {what} hidden)", self.name_of(id));
            // Keep a selection the canvas can show.
            if self.selected.is_some_and(|s| !self.view.is_visible(s)) {
                self.selected = Some(id);
            }
        }
    }

    fn expand_all(&mut self) {
        if self.collapsed.is_empty() {
            return;
        }
        self.collapsed.clear();
        self.layout_dirty = true;
        self.status = "Expanded every branch".into();
    }

    /// Focus on the whole tree with every branch expanded.
    fn show_all(&mut self) {
        self.collapsed.clear();
        self.house_filter = None;
        self.set_focus(BranchFocus::All);
    }

    /// Distinct houses of the tree, recomputed only after a change.
    fn tree_houses(&mut self) -> Arc<Vec<String>> {
        match &self.houses_cache {
            Some((rev, houses)) if *rev == self.revision => houses.clone(),
            _ => {
                let houses = Arc::new(self.doc.houses());
                self.houses_cache = Some((self.revision, houses.clone()));
                houses
            }
        }
    }

    /// What the Succession highlight marks, recomputed only after a change.
    fn succession_highlight(&mut self) -> Arc<SuccessionHighlight> {
        match &self.succession_cache {
            Some((rev, h)) if *rev == self.revision => h.clone(),
            _ => {
                let h = Arc::new(SuccessionHighlight {
                    rulers: self.doc.rulers(),
                    people: self.doc.succession_people(),
                    parent_child: self.doc.succession_parent_child(),
                });
                self.succession_cache = Some((self.revision, h.clone()));
                h
            }
        }
    }

    /// Shows only `house` (and its members' partners), or every house for
    /// `None`. A view setting: the document and its history are untouched.
    fn set_house_filter(&mut self, house: Option<String>) {
        let house = house
            .filter(|h| !h.trim().is_empty())
            .filter(|_| self.modules.has(dynasty::HOUSE_FILTER));
        if house == self.house_filter {
            return;
        }
        self.status = match &house {
            Some(h) => format!("Showing {h} and partners"),
            None => "Showing every house".into(),
        };
        self.house_filter = house;
        self.layout_dirty = true;
        self.fit_requested = true;
        self.pan_target = None;
    }

    /// Turns the Succession highlight on or off.
    fn toggle_succession(&mut self) {
        if !self.succession && !self.modules.has(dynasty::SUCCESSION) {
            return;
        }
        self.succession = !self.succession;
        self.status = if !self.succession {
            "Succession highlight off".into()
        } else {
            match self.doc.rulers().len() {
                0 => "Succession highlight on: no rulers yet (tick “Ruler / Succession” in the \
                      Inspector)"
                    .into(),
                1 => "Highlighting 1 ruler".into(),
                n => format!("Highlighting {n} rulers and their succession"),
            }
        };
    }

    /// Makes `id` the Home Person, or clears the anchor with `None`, as its
    /// own undo step.
    fn set_home_person(&mut self, id: Option<PersonId>) {
        let r = self.mutate(|d| d.set_home_person(id));
        if r.is_ok() {
            self.history.drop_last_if_unchanged(&self.doc);
            self.revision += 1;
            self.status = match id {
                Some(h) => format!("{} is now the Home Person", self.name_of(h)),
                None => "Cleared the Home Person".into(),
            };
        }
    }

    /// Selects the Home Person, widens the view so they are shown, and
    /// centres the canvas on them. Without a Home Person it says how to set one.
    fn go_to_home(&mut self) {
        let Some(home) = self.doc.home_person() else {
            self.status = "No Home Person yet: select a person and choose Set as Home Person \
                           in the Inspector"
                .into();
            return;
        };
        self.selected = Some(home);
        self.ensure_visible(home);
        self.center_requested = Some(home);
        self.status = format!("Home Person: {}", self.name_of(home));
    }

    /// The Inspector's Home Person row: a toggle for `id`, and, when another
    /// person is the Home Person, a line with their relationship to them.
    fn home_person_controls(&mut self, ui: &mut egui::Ui, id: PersonId) {
        let home = self.doc.home_person();
        let mut change = None;
        let mut toggle = Rect::NOTHING;
        ui.horizontal_wrapped(|ui| {
            if home == Some(id) {
                let r = ui
                    .button("Home Person ★")
                    .on_hover_text("Clear the Home Person");
                toggle = r.rect;
                if r.clicked() {
                    change = Some(None);
                }
            } else {
                let r = ui.button("Set as Home Person").on_hover_text(
                    "The anchor relationships are measured from; Go to Home selects it",
                );
                toggle = r.rect;
                if r.clicked() {
                    change = Some(Some(id));
                }
            }
        });
        #[cfg(test)]
        {
            self.home_toggle = Some(toggle);
        }
        if let Some(text) = self.home_relation_text(id) {
            let shown = egui::RichText::new(&text).weak();
            ui.add(egui::Label::new(shown).truncate())
                .on_hover_text(text);
        }
        if let Some(next) = change {
            self.set_home_person(next);
        }
    }

    /// "Relationship to <Home>: <relationship>" for `id`, or `None` when
    /// there is no Home Person or `id` is the Home Person. Cached until the
    /// document, the Home Person or the person shown changes.
    fn home_relation_text(&mut self, id: PersonId) -> Option<String> {
        let home = self.doc.home_person()?;
        if home == id {
            return None;
        }
        let key = (self.revision, Some(home), id);
        if let Some((cached, text)) = &self.home_relation {
            if *cached == key {
                return text.clone();
            }
        }
        let text = lineage_core::find_relationships(&self.doc, home, id)
            .ok()
            .map(|s| format!("Relationship to {}: {}", self.name_of(home), s.headline()));
        self.home_relation = Some((key, text.clone()));
        text
    }

    /// Sets whether `id` is a ruler, as its own undo step.
    fn set_ruler(&mut self, id: PersonId, ruler: bool) {
        let r = self.mutate(|d| {
            let data = d
                .person_data_mut(id)
                .ok_or(lineage_core::TreeError::UnknownPerson(id))?;
            data.is_ruler = ruler;
            Ok::<_, lineage_core::TreeError>(())
        });
        if r.is_ok() {
            self.history.drop_last_if_unchanged(&self.doc);
            self.revision += 1;
            self.status = if ruler {
                format!("Marked {} as a ruler", self.name_of(id))
            } else {
                format!("{} is no longer marked as a ruler", self.name_of(id))
            };
        }
    }

    /// Sets the recorded sex / gender of `id`, as its own undo step.
    fn set_sex(&mut self, id: PersonId, sex: lineage_core::Sex) {
        let r = self.mutate(|d| {
            let data = d
                .person_data_mut(id)
                .ok_or(lineage_core::TreeError::UnknownPerson(id))?;
            data.sex = sex;
            Ok::<_, lineage_core::TreeError>(())
        });
        if r.is_ok() {
            self.history.drop_last_if_unchanged(&self.doc);
            self.revision += 1;
            self.status = format!("Set sex / gender of {} to {sex}", self.name_of(id));
        }
    }

    /// Widens the view so `id` is on the canvas: first expands the
    /// collapsed people above them, then everything, then drops the focus.
    fn ensure_visible(&mut self, id: PersonId) {
        if !self.doc.contains(id) {
            return;
        }
        self.refresh_view();
        if self.view.is_visible(id) {
            return;
        }
        let ancestors = self.doc.ancestors(id);
        let steps: [fn(&mut Self, &BTreeSet<PersonId>); 4] = [
            |app, anc| app.collapsed.retain(|c| !anc.contains(c)),
            |app, _| app.collapsed.clear(),
            |app, _| app.house_filter = None,
            |app, _| app.focus = BranchFocus::All,
        ];
        for step in steps {
            step(self, &ancestors);
            self.layout_dirty = true;
            self.refresh_view();
            if self.view.is_visible(id) {
                break;
            }
        }
    }

    fn request_zoom(&mut self, factor: f32) {
        self.zoom_requested = Some(self.zoom_requested.unwrap_or(1.0) * factor);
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
        self.end_text_edit_on_blur();
        let before = self.doc.clone();
        let r = f(&mut self.doc);
        if r.is_ok() {
            self.history.record(before, self.selected);
        }
        r
    }

    /// Opens a typing session for `field` of `id` unless it is already the
    /// open one; opening records one undo step for the whole session. A
    /// previous session is finished as if its field lost focus (a place or date is
    /// auto-formatted in that session's step); returns that session.
    fn begin_text_edit(&mut self, id: PersonId, field: TextField) -> Option<(PersonId, TextField)> {
        if self.text_edit == Some((id, field)) {
            return None;
        }
        let previous = self.text_edit;
        self.end_text_edit_on_blur();
        self.history.record(self.doc.clone(), self.selected);
        self.text_edit = Some((id, field));
        previous
    }

    /// Applies an inspector text edit. The first change in a field opens a
    /// session and records one undo step; further keystrokes extend it.
    fn edit_text(&mut self, id: PersonId, field: TextField, mut data: PersonData) {
        // `data` was copied before the previous session was finished: keep
        // that field's (possibly auto-formatted) value from the document.
        if let Some((prev_id, prev)) = self.begin_text_edit(id, field) {
            if prev_id == id && prev != field {
                if let (Some(cur), Some(slot)) = (
                    self.doc
                        .person(id)
                        .and_then(|p| person_field(&p.data, prev)),
                    person_field_mut(&mut data, prev),
                ) {
                    *slot = cur.clone();
                }
            }
        }
        let house_changed = self
            .doc
            .person(id)
            .is_some_and(|p| p.data.house != data.house);
        if self.doc.update_person(id, data).is_ok() {
            self.revision += 1;
            self.refresh_search();
            // An active house filter decides who is shown, so a house edit
            // must recompute the view (and drop a filter left empty).
            if house_changed && self.house_filter.is_some() {
                self.layout_dirty = true;
            }
        }
    }

    /// Applies an edit of the marriage details of `id` and `partner`,
    /// coalesced into sessions exactly like [`Self::edit_text`].
    fn edit_marriage(
        &mut self,
        id: PersonId,
        partner: PersonId,
        field: TextField,
        mut data: MarriageData,
    ) {
        // As in `edit_text`: keep the place or date just auto-formatted
        // when the other field of the same partnership starts a session in
        // the same frame.
        if let Some((prev_id, prev)) = self.begin_text_edit(id, field) {
            if prev_id == id && prev.partner() == Some(partner) && prev != field {
                if let Some(cur) = self.doc.marriage(id, partner) {
                    match prev {
                        TextField::MarriagePlace(_) => data.place = cur.place.clone(),
                        _ => data.date = cur.date.clone(),
                    }
                }
            }
        }
        if self.doc.set_marriage(id, partner, data).is_ok() {
            self.revision += 1;
        }
    }

    /// Closes the typing session because its field lost focus. A place or
    /// date field is auto-formatted first (when enabled), inside the
    /// session's undo step, so typing plus formatting undo together.
    fn end_text_edit_on_blur(&mut self) {
        if let Some((id, field)) = self.text_edit {
            if self.auto_format_places {
                if let Some(format) = field.formatter() {
                    self.format_field(id, field, format);
                }
            }
        }
        self.end_text_edit();
    }

    /// Rewrites the text of `field` of `id` with `format`, in the open
    /// session; nothing changes when the text is already formatted.
    fn format_field(&mut self, id: PersonId, field: TextField, format: fn(&str) -> String) {
        if let Some(partner) = field.partner() {
            let Some(mut m) = self.doc.marriage(id, partner).cloned() else {
                return;
            };
            let text = match field {
                TextField::MarriagePlace(_) => &mut m.place,
                _ => &mut m.date,
            };
            let formatted = format(text);
            if formatted != *text {
                *text = formatted;
                if self.doc.set_marriage(id, partner, m).is_ok() {
                    self.revision += 1;
                }
            }
            return;
        }
        let Some(mut data) = self.doc.person(id).map(|p| p.data.clone()) else {
            return;
        };
        let Some(text) = person_field_mut(&mut data, field) else {
            return;
        };
        let formatted = format(text);
        if formatted != *text {
            *text = formatted;
            if self.doc.update_person(id, data).is_ok() {
                self.revision += 1;
                self.refresh_search();
            }
        }
    }

    /// Distinct places of the tree, recomputed only after a change.
    fn tree_places(&mut self) -> TreePlaces {
        match &self.places_cache {
            Some((rev, places)) if *rev == self.revision => places.clone(),
            _ => {
                let places = Arc::new(self.doc.distinct_places());
                self.places_cache = Some((self.revision, places.clone()));
                places
            }
        }
    }

    /// The gazetteer of the enabled gazetteer packs (the built-in one when
    /// there are none), loading it if the packs changed. A pack that can not
    /// be read is left out and reported once in the status bar.
    fn place_gazetteer(&mut self) -> Arc<GazetteerLoad> {
        let load = self.gazetteer.get(&self.packs);
        let reported = self
            .gazetteer_reported
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(r, &load));
        if !reported {
            if let Some(f) = load.errors.first() {
                self.status = format!(
                    "Gazetteer pack “{}” could not be used ({}); place suggestions use the \
                     other packs and the built-in gazetteer",
                    f.name, f.error
                );
            }
            self.gazetteer_reported = Some(load.clone());
        }
        load
    }

    /// Tree places, place index and suggestion memo for place fields.
    fn place_completer(&mut self) -> PlaceCompleter {
        let tree = self.tree_places();
        let index = self.place_gazetteer().index.clone();
        let memo = match &self.place_memo {
            Some((t, i, memo)) if Arc::ptr_eq(t, &tree) && Arc::ptr_eq(i, &index) => memo.clone(),
            _ => {
                let memo = Arc::new(Mutex::new(None));
                self.place_memo = Some((tree.clone(), index.clone(), memo.clone()));
                memo
            }
        };
        PlaceCompleter { tree, index, memo }
    }

    /// Closes the typing session, dropping its step if nothing changed.
    fn end_text_edit(&mut self) {
        if self.text_edit.take().is_some() {
            self.history.drop_last_if_unchanged(&self.doc);
        }
        self.finish_history_step();
    }

    fn finish_history_step(&mut self) {
        if self.history.finish_step() {
            for reference in self.portrait_store.prune_staged(&self.doc, &self.history) {
                self.thumbnails.remove(&reference);
            }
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
        self.text_undo_epoch += 1;
        if self.confirm_delete.is_some_and(|id| !self.doc.contains(id)) {
            self.confirm_delete = None;
        }
        self.add_choice = None;
        // The restored tree may hand the dialog's ids to other people.
        self.merge = None;
        self.status = what.into();
        self.mark_structure_changed();
        // The restored tree may reuse ids of people dismissed or listed.
        self.reset_duplicates();
    }

    fn select_new(&mut self, id: PersonId) {
        self.selected = Some(id);
        self.center_requested = Some(id);
        self.focus_name = true;
        self.mark_structure_changed();
        self.ensure_visible(id);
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

    /// Starts adding a child to `parent`. With no partners or co-parents
    /// the child is added at once; otherwise the user picks the other
    /// parent (or none) first.
    fn begin_add_child(&mut self, parent: PersonId) {
        let partners = self.doc.partners_of(parent);
        let mut options = partners.clone();
        for child in self.doc.children_of(parent) {
            options.extend(
                self.doc
                    .parents_of(child)
                    .into_iter()
                    .filter(|&p| p != parent),
            );
        }
        options.sort();
        options.dedup();
        if options.is_empty() {
            let r = self.mutate(|d| d.add_child_with(parent, None, PersonData::named("New child")));
            self.apply_add(r);
            return;
        }
        let co_parent = match partners.as_slice() {
            [only] => Some(*only),
            _ => None,
        };
        self.add_choice = Some(AddChoice::Child {
            parent,
            options,
            co_parent,
            link_partners: false,
        });
    }

    /// Starts adding a parent to `child`. A second parent asks whether to
    /// also partner the existing one.
    fn begin_add_parent(&mut self, child: PersonId) {
        match self.doc.parents_of(child).as_slice() {
            [existing] => {
                self.add_choice = Some(AddChoice::Parent {
                    child,
                    existing: *existing,
                    link_partners: false,
                });
            }
            _ => {
                let r = self
                    .mutate(|d| d.add_parent_with(child, PersonData::named("New parent"), false));
                self.apply_add(r);
            }
        }
    }

    /// Carries out a confirmed [`AddChoice`] as one undo step.
    fn finish_add(&mut self, choice: AddChoice) {
        let r = self.mutate(|d| {
            // Work on a copy so a failure part-way leaves `d` untouched.
            let mut next = d.clone();
            let id = match choice {
                AddChoice::Child {
                    parent,
                    co_parent,
                    link_partners,
                    ..
                } => {
                    let id =
                        next.add_child_with(parent, co_parent, PersonData::named("New child"))?;
                    if let (Some(cp), true) = (co_parent, link_partners) {
                        if !next.are_partners(parent, cp) {
                            next.link_partners(parent, cp)?;
                        }
                    }
                    id
                }
                AddChoice::Parent {
                    child,
                    link_partners,
                    ..
                } => next.add_parent_with(child, PersonData::named("New parent"), link_partners)?,
            };
            *d = next;
            Ok(id)
        });
        self.apply_add(r);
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

    // ----- person merging -------------------------------------------------

    /// Opens the "Merge People" dialog keeping `keep` and absorbing
    /// `absorb`, with suggested field choices.
    fn open_merge(&mut self, keep: PersonId, absorb: PersonId) {
        self.end_text_edit_on_blur();
        match MergePlan::new(&self.doc, keep, absorb) {
            Ok(plan) => {
                self.merge = Some(MergeDialog {
                    plan,
                    preview: None,
                })
            }
            Err(e) => self.status = format!("Cannot merge: {e}"),
        }
    }

    /// Recomputes the dialog's preview when its plan or the tree changed.
    fn refresh_merge_preview(&mut self) {
        let revision = self.revision;
        let Some(dialog) = &mut self.merge else {
            return;
        };
        let fresh = matches!(&dialog.preview,
            Some((rev, plan, _)) if *rev == revision && *plan == dialog.plan);
        if !fresh {
            let preview = self.doc.preview_merge(&dialog.plan);
            dialog.preview = Some((revision, dialog.plan.clone(), preview));
        }
    }

    /// The open dialog's preview, brought up to date.
    fn merge_preview(&mut self) -> Option<Result<MergePreview, MergeError>> {
        self.refresh_merge_preview();
        self.merge
            .as_ref()
            .and_then(|d| d.preview.as_ref())
            .map(|(_, _, p)| p.clone())
    }

    fn set_merge_choice(&mut self, field: MergeField, choice: MergeFieldChoice) {
        if let Some(d) = &mut self.merge {
            d.plan.choices.set(field, choice);
        }
    }

    fn set_merge_notes(&mut self, choice: NotesChoice) {
        if let Some(d) = &mut self.merge {
            d.plan.choices.notes = choice;
        }
    }

    /// Exchanges the kept and absorbed people; the chosen facts stay.
    fn swap_merge(&mut self) {
        if let Some(d) = &mut self.merge {
            d.plan = d.plan.swapped();
        }
    }

    /// Commits the dialog's merge as one undo step and closes the dialog.
    /// Selection, branch focus and collapsed branches that referred to the
    /// absorbed person move to the kept one. Returns whether it merged.
    fn execute_merge(&mut self) -> bool {
        let Some(plan) = self.merge.as_ref().map(|d| d.plan.clone()) else {
            return false;
        };
        let (keep, absorb) = (plan.keep, plan.absorb);
        let absorbed_name = self.name_of(absorb);
        match self.mutate(|d| d.merge_people(&plan)) {
            Ok(preview) => {
                self.merge = None;
                if self.selected == Some(absorb) {
                    self.selected = Some(keep);
                }
                if self.collapsed.remove(&absorb) {
                    self.collapsed.insert(keep);
                }
                self.focus = refocus(self.focus, absorb, keep);
                if self.confirm_delete == Some(absorb) {
                    self.confirm_delete = None;
                }
                self.add_choice = None;
                self.status = format!(
                    "Merged {absorbed_name} into {}{}",
                    self.name_of(keep),
                    match preview.deduplicated_links {
                        0 => String::new(),
                        n => format!(" ({n} duplicate link(s) combined)"),
                    }
                );
                self.mark_structure_changed();
                if self.duplicates.is_some() {
                    self.request_duplicate_scan();
                }
                true
            }
            Err(e) => {
                self.status = format!("Merge failed: {e}");
                false
            }
        }
    }

    // ----- search --------------------------------------------------------

    // ----- duplicate detection --------------------------------------------

    /// Opens the "Find Duplicates" panel (or refreshes it) and scans the
    /// current tree on a background thread, leaving out dismissed pairs.
    /// Never changes the tree. The previous results stay visible until the
    /// new ones arrive.
    ///
    /// At most one scan thread runs: a request while one is running
    /// cancels it, and the newest request starts once it has stopped.
    fn request_duplicate_scan(&mut self) {
        self.duplicate_request += 1;
        let panel = self.duplicates.get_or_insert_with(DuplicatesPanel::default);
        panel.request = self.duplicate_request;
        panel.error = None;
        match &self.duplicate_worker {
            Some(worker) => worker.cancel(),
            None => self.start_duplicate_worker(),
        }
    }

    /// Closes the "Find Duplicates" panel and cancels its scan. The thread
    /// stays tracked until it stops, so reopening cannot start a second.
    fn close_duplicates_panel(&mut self) {
        self.duplicates = None;
        if let Some(worker) = &self.duplicate_worker {
            worker.cancel();
        }
    }

    /// Starts a scan thread for the panel's latest request. If no thread
    /// can be started, the panel shows the error; the UI never scans.
    fn start_duplicate_worker(&mut self) {
        debug_assert!(self.duplicate_worker.is_none(), "one scan thread at a time");
        let Some(panel) = &mut self.duplicates else {
            return;
        };
        let request = panel.request;
        let revision = self.revision;
        let doc = self.doc.clone();
        let exclude = self.dismissed_duplicates.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let flag = Arc::clone(&cancel);
        let job = move || {
            let options = ScanOptions {
                exclude: Some(&exclude),
                cancel: Some(&flag),
                ..ScanOptions::new(DEFAULT_CANDIDATE_LIMIT)
            };
            let scan = scan_duplicates_with(&doc, &options);
            let _ = tx.send(ScanReply {
                request,
                revision,
                scan,
            });
        };
        #[cfg(test)]
        let spawned = if self.fail_duplicate_spawn {
            Err(std::io::Error::other("no threads"))
        } else {
            std::thread::Builder::new()
                .name("duplicate-scan".into())
                .spawn(job)
        };
        #[cfg(not(test))]
        let spawned = std::thread::Builder::new()
            .name("duplicate-scan".into())
            .spawn(job);
        match spawned {
            Ok(_) => {
                self.duplicate_worker = Some(ScanWorker {
                    request,
                    cancel,
                    rx,
                })
            }
            Err(e) => {
                let msg = format!("Could not start the duplicate scan: {e}");
                panel.error = Some(msg.clone());
                self.status = msg;
            }
        }
    }

    /// Clears dismissals and, if the panel is open, drops its (possibly
    /// stale) results and rescans: after the tree was replaced or restored
    /// by undo / redo, ids may name different people.
    fn reset_duplicates(&mut self) {
        self.dismissed_duplicates.clear();
        if let Some(panel) = &mut self.duplicates {
            panel.result = None;
            self.request_duplicate_scan();
        }
    }

    /// Takes the running scan's reply, if it has finished. Returns whether
    /// a scan is (still or newly) running. Runs every frame, also with the
    /// panel closed, so a cancelled thread is noticed once it stops.
    fn poll_duplicate_scan(&mut self) -> bool {
        let Some(worker) = &self.duplicate_worker else {
            return false;
        };
        match worker.rx.try_recv() {
            Ok(reply) => self.finish_duplicate_worker(Some(reply)),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.finish_duplicate_worker(None),
        }
        self.duplicate_worker.is_some()
    }

    /// Handles the end of the running scan (`None`: its thread died). The
    /// reply is kept only if the panel is open, it answers the latest
    /// request and it was not cancelled; otherwise the latest request (if
    /// the panel is open) starts now.
    fn finish_duplicate_worker(&mut self, reply: Option<ScanReply>) {
        let Some(worker) = self.duplicate_worker.take() else {
            return;
        };
        let Some(panel) = &mut self.duplicates else {
            return; // Closed meanwhile: nothing to show.
        };
        let answered = reply.as_ref().map_or(worker.request, |r| r.request);
        if answered != panel.request {
            self.start_duplicate_worker();
            return;
        }
        match reply.map(|r| (r.revision, r.scan)) {
            Some((revision, Some(scan))) => panel.result = Some((revision, scan)),
            Some((_, None)) => self.start_duplicate_worker(),
            None => {
                panel.error = Some("The duplicate scan failed".into());
                self.status = "Duplicate scan failed".into();
            }
        }
    }

    /// Blocks until no scan is running (tests only).
    #[cfg(test)]
    fn wait_for_duplicate_scan(&mut self) {
        while let Some(worker) = &self.duplicate_worker {
            let reply = worker.rx.recv_timeout(Duration::from_secs(30));
            assert!(
                !matches!(reply, Err(mpsc::RecvTimeoutError::Timeout)),
                "scan finishes"
            );
            self.finish_duplicate_worker(reply.ok());
        }
    }

    /// Candidates of the open panel that were not dismissed and whose
    /// people still exist (tests only; the panel counts them as it draws).
    #[cfg(test)]
    fn visible_duplicates(&self) -> Vec<&DuplicateCandidate> {
        let Some(panel) = &self.duplicates else {
            return Vec::new();
        };
        panel
            .candidates()
            .iter()
            .filter(|c| self.duplicate_status(c) == PairStatus::Visible)
            .collect()
    }

    /// How many of `candidates` are (visible, dismissed, deleted).
    fn count_duplicates(&self, candidates: &[DuplicateCandidate]) -> (usize, usize, usize) {
        let mut n = (0, 0, 0);
        for c in candidates {
            match self.duplicate_status(c) {
                PairStatus::Visible => n.0 += 1,
                PairStatus::Dismissed => n.1 += 1,
                PairStatus::Deleted => n.2 += 1,
            }
        }
        n
    }

    /// [`Self::count_duplicates`] of the open panel (tests only).
    #[cfg(test)]
    fn duplicate_counts(&self) -> (usize, usize, usize) {
        self.duplicates
            .as_ref()
            .map_or((0, 0, 0), |p| self.count_duplicates(p.candidates()))
    }

    fn duplicate_status(&self, c: &DuplicateCandidate) -> PairStatus {
        if !self.doc.contains(c.a) || !self.doc.contains(c.b) {
            PairStatus::Deleted
        } else if self.dismissed_duplicates.contains(&c.pair()) {
            PairStatus::Dismissed
        } else {
            PairStatus::Visible
        }
    }

    /// Selects `id` and centres the canvas on it.
    fn jump_to(&mut self, id: PersonId) {
        if self.doc.contains(id) {
            self.ensure_visible(id);
            self.selected = Some(id);
            self.center_requested = Some(id);
        }
    }

    /// Hides a pair for this session. When the list was cut off at the
    /// limit, rescans so the next most likely pair takes its place.
    fn dismiss_duplicate(&mut self, pair: (PersonId, PersonId)) {
        self.dismissed_duplicates.insert(pair);
        let truncated = self
            .duplicates
            .as_ref()
            .and_then(|p| p.result.as_ref())
            .is_some_and(|(_, scan)| scan.truncated());
        if truncated {
            self.request_duplicate_scan();
        }
    }

    /// Lists dismissed pairs again (scans leave them out, so rescan).
    fn restore_dismissed_duplicates(&mut self) {
        self.dismissed_duplicates.clear();
        if self.duplicates.is_some() {
            self.request_duplicate_scan();
        }
    }

    // ----- timeline -------------------------------------------------------

    /// Opens the "Timeline" window, or keeps it open as the user shaped it.
    /// The scope starts on the selected person's family (or the Home Person's
    /// when nobody is selected), or on the whole tree when there is neither.
    fn open_timeline(&mut self) {
        if self.timeline.is_some() {
            return;
        }
        let anchor = self.selected.or(self.doc.home_person());
        let scope = if anchor.is_some() {
            TimelineScope::SelectedFamily
        } else {
            TimelineScope::WholeTree
        };
        self.timeline = Some(TimelinePanel {
            scope,
            anchor,
            data: None,
            #[cfg(test)]
            layout: TimelineLayout::default(),
        });
    }

    /// Forgets the anchor and the computed data when the tree is replaced:
    /// the old anchor's id names someone in the old tree. The new tree's Home
    /// Person becomes the anchor.
    fn reset_timeline(&mut self) {
        let home = self.doc.home_person();
        if let Some(panel) = &mut self.timeline {
            panel.anchor = home;
            panel.data = None;
        }
    }

    fn apply_timeline_action(&mut self, action: TimelineAction) {
        match action {
            TimelineAction::Scope(scope) => {
                if let Some(panel) = &mut self.timeline {
                    panel.scope = scope;
                }
            }
            TimelineAction::UseSelected => {
                let selected = self.selected;
                if let Some(panel) = &mut self.timeline {
                    panel.anchor = selected;
                }
            }
            TimelineAction::Jump(id) => self.jump_to(id),
        }
    }

    /// The non-modal "Timeline" window. It only reads the document. A click
    /// on a person selects them and centres the tree canvas on them.
    fn timeline_panel(&mut self, ctx: &egui::Context) {
        let Some(mut panel) = self.timeline.take() else {
            return;
        };
        if panel.anchor.is_some_and(|a| !self.doc.contains(a)) {
            panel.anchor = None;
        }
        let key = (self.revision, panel.scope, panel.anchor);
        if panel.data.as_ref().is_none_or(|(k, _)| *k != key) {
            let data = TimelineData::compute(&self.doc, panel.scope, panel.anchor);
            panel.data = Some((key, data));
        }
        #[cfg(test)]
        {
            panel.layout = TimelineLayout::default();
        }
        let pal = self.palette();
        let selected = self.selected;
        let doc = &self.doc;
        let mut open = true;
        let mut action = None;
        egui::Window::new("Timeline")
            .id(egui::Id::unique("timeline_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(780.0)
            .default_height(460.0)
            .show(ctx, |ui| {
                action = timeline_body(ui, pal, &mut panel, doc, selected);
            });
        if !open {
            self.close_timeline();
            return;
        }
        self.timeline = Some(panel);
        if let Some(action) = action {
            self.apply_timeline_action(action);
        }
    }

    fn close_timeline(&mut self) {
        self.timeline = None;
    }

    // ----- tree validation ------------------------------------------------

    /// Opens the "Validate Tree" window (or keeps it open) and validates.
    fn open_validation(&mut self) {
        self.validation.get_or_insert_with(ValidationPanel::default);
        self.refresh_validation();
    }

    fn close_validation(&mut self) {
        self.validation = None;
    }

    /// Re-validates whenever the document revision changed, so the open
    /// window always describes the current tree. Validation only reads
    /// the document: it never changes or "fixes" anything.
    fn refresh_validation(&mut self) {
        let Some(panel) = &mut self.validation else {
            return;
        };
        if panel
            .report
            .as_ref()
            .is_some_and(|(rev, _)| *rev == self.revision)
        {
            return;
        }
        let report = validate_with(&self.doc, &ValidationOptions::new());
        panel.report = Some((self.revision, report));
    }

    /// The current report of the open window (tests only).
    #[cfg(test)]
    fn validation_report(&self) -> Option<&ValidationReport> {
        self.validation.as_ref()?.report.as_ref().map(|(_, r)| r)
    }

    /// The non-modal "Validate Tree" window: counts per severity (each a
    /// filter), then the findings grouped by severity with a link to each
    /// person involved.
    fn validation_panel(&mut self, ctx: &egui::Context) {
        self.refresh_validation();
        let Some(mut panel) = self.validation.take() else {
            return;
        };
        #[cfg(test)]
        {
            panel.filters = [None; 3];
        }
        let pal = self.palette();
        let mut open = true;
        let mut jump = None;
        let mut layout = ValidationLayout::default();
        egui::Window::new("Validate Tree")
            .id(egui::Id::unique("validate_tree"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(480.0)
            .default_height(440.0)
            .show(ctx, |ui| {
                ui.label(
                    "Checks relationships and dates for structural errors and historical \
                     implausibilities. Lineage never changes anything on its own: jump to \
                     the people involved to review each finding.",
                );
                let Some((_, report)) = &panel.report else {
                    return;
                };
                let counts = Severity::ALL.map(|s| report.count(s));
                ui.horizontal_wrapped(|ui| {
                    for (i, sev) in Severity::ALL.into_iter().enumerate() {
                        let text = egui::RichText::new(severity_count(sev, counts[i]))
                            .color(severity_color(pal, sev))
                            .strong();
                        let _r = ui
                            .checkbox(&mut panel.shown[i], text)
                            .on_hover_text(format!(
                                "Show or hide {}",
                                severity_count(sev, 2).trim_start_matches("2 ")
                            ));
                        #[cfg(test)]
                        {
                            panel.filters[i] = Some(_r.rect);
                        }
                    }
                });
                ui.weak(format!(
                    "{} {} checked · updates as you edit",
                    report.people_checked,
                    if report.people_checked == 1 {
                        "person"
                    } else {
                        "people"
                    }
                ));
                ui.separator();
                if report.issues.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.heading("No problems found");
                        ui.label("Every relationship and date looks consistent.");
                        ui.add_space(12.0);
                    });
                    return;
                }
                if report.is_clean() {
                    ui.label("No errors or warnings; only informational notes remain.");
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height((ctx.content_rect().height() - 240.0).max(120.0))
                    .show(ui, |ui| {
                        let mut any = false;
                        for (i, sev) in Severity::ALL.into_iter().enumerate() {
                            if !panel.shown[i] || counts[i] == 0 {
                                continue;
                            }
                            any = true;
                            let title = egui::RichText::new(severity_count(sev, counts[i]))
                                .color(severity_color(pal, sev))
                                .strong();
                            egui::CollapsingHeader::new(title)
                                .id_salt(("validation_group", i))
                                .default_open(true)
                                .show(ui, |ui| {
                                    for issue in report.issues.iter().filter(|x| x.severity == sev)
                                    {
                                        if let Some(id) =
                                            self.validation_row(ui, pal, issue, &mut layout)
                                        {
                                            jump = Some(id);
                                        }
                                    }
                                });
                        }
                        if !any {
                            ui.weak("Every finding is hidden by the filters above.");
                        }
                    });
            });
        #[cfg(test)]
        {
            panel.layout = layout;
        }
        #[cfg(not(test))]
        drop(layout);
        self.validation = Some(panel);
        if !open {
            self.close_validation();
            return;
        }
        if let Some(id) = jump {
            self.jump_to(id);
            self.status = format!("Showing {}", self.name_of(id));
        }
    }

    /// One finding of the "Validate Tree" window; returns the person whose
    /// link was clicked.
    fn validation_row(
        &self,
        ui: &mut egui::Ui,
        pal: &Palette,
        issue: &ValidationIssue,
        layout: &mut ValidationLayout,
    ) -> Option<PersonId> {
        /// People linked inline; the rest sit behind "Show all N people".
        const SHOWN: usize = 6;
        let mut jump = None;
        let mut person_links = |ui: &mut egui::Ui, people: &[PersonId]| {
            ui.horizontal_wrapped(|ui| {
                for &id in people {
                    match self.doc.person(id) {
                        Some(p) => {
                            let r = ui
                                .small_button(format!("→ {}", p.display_name()))
                                .on_hover_text("Select this person and show them on the canvas");
                            layout.links.push((id, r.rect));
                            if r.clicked() {
                                jump = Some(id);
                            }
                        }
                        None => {
                            ui.add_enabled(
                                false,
                                egui::Button::new(format!("{id} (missing)")).small(),
                            );
                        }
                    }
                }
            });
        };
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new(issue.kind.label())
                    .color(severity_color(pal, issue.severity))
                    .strong(),
            )
            .on_hover_text(issue.kind.code());
            ui.label(&issue.message);
            let (first, rest) = issue.people.split_at(issue.people.len().min(SHOWN));
            person_links(ui, first);
            if !rest.is_empty() {
                let header = egui::CollapsingHeader::new(format!(
                    "Show all {} people (+{} more)",
                    issue.people.len(),
                    rest.len()
                ))
                .id_salt(("validation_people", issue.kind, issue.people[0]))
                .default_open(false)
                .show(ui, |ui| person_links(ui, rest));
                layout.expanders.push(header.header_response.rect);
            }
        });
        jump
    }

    // ----- relationship finder --------------------------------------------

    /// Opens the "Find Relationship" window. A new window starts with the
    /// Home Person as person A when one is set, else the selected person.
    /// An open window is left as the user shaped it.
    fn open_relationship_finder(&mut self) {
        if self.relationship.is_none() {
            self.relationship = Some(RelationshipPanel {
                a: self.doc.home_person().or(self.selected),
                ..RelationshipPanel::default()
            });
        }
        self.refresh_relationship();
    }

    /// Closes the window, which also removes the canvas highlight.
    fn close_relationship_finder(&mut self) {
        self.relationship = None;
        self.fit_path_requested = false;
    }

    /// Forgets the chosen people when the tree is replaced: the new tree's
    /// ids name other people.
    fn reset_relationship(&mut self) {
        if let Some(panel) = &mut self.relationship {
            *panel = RelationshipPanel::default();
        }
        self.fit_path_requested = false;
    }

    /// Drops chosen people who no longer exist and recomputes the result
    /// whenever the people or the document revision changed, so the
    /// window and the highlight never show a stale path.
    fn refresh_relationship(&mut self) {
        let Some(panel) = &mut self.relationship else {
            return;
        };
        for slot in [&mut panel.a, &mut panel.b] {
            if slot.is_some_and(|id| !self.doc.contains(id)) {
                *slot = None;
            }
        }
        let (Some(a), Some(b)) = (panel.a, panel.b) else {
            panel.result = None;
            panel.active = 0;
            return;
        };
        let key = (self.revision, a, b);
        let previous = panel.result.as_ref().map(|(k, _)| *k);
        if previous == Some(key) {
            return;
        }
        if previous.is_none_or(|(_, pa, pb)| (pa, pb) != (a, b)) {
            panel.active = 0;
        }
        let result = find_relationships(&self.doc, a, b);
        let paths = result.as_ref().map_or(0, |s| s.paths.len());
        if panel.active >= paths {
            panel.active = 0;
        }
        panel.result = Some((key, result));
    }

    /// The path shown in the open window, if its result is current.
    fn active_relationship_path(&self) -> Option<&RelationshipPath> {
        let panel = self.relationship.as_ref()?;
        let ((rev, _, _), Ok(summary)) = panel.result.as_ref()? else {
            return None;
        };
        if *rev != self.revision {
            return None;
        }
        summary.paths.get(panel.active)
    }

    /// People and connectors of the active path, for the canvas.
    fn relationship_highlight(&mut self) -> Option<PathHighlight> {
        self.refresh_relationship();
        let path = self.active_relationship_path()?;
        Some(PathHighlight {
            people: path
                .people()
                .into_iter()
                .filter(|id| self.doc.contains(*id))
                .collect(),
            parent_child: path.parent_child_edges().into_iter().collect(),
            partners: path.partner_edges().into_iter().collect(),
        })
    }

    /// People matching a picker filter (best first, at most
    /// [`PICKER_LIMIT`]) and how many matched in all.
    fn relationship_matches(&self, query: &str) -> (Vec<PersonId>, usize) {
        let hits = self.doc.search_people(query);
        let total = hits.len();
        (hits.into_iter().take(PICKER_LIMIT).collect(), total)
    }

    fn apply_relationship_action(&mut self, action: RelationshipAction) {
        match action {
            RelationshipAction::Set(slot, id) => {
                if let Some(panel) = &mut self.relationship {
                    if self.doc.contains(id) {
                        match slot {
                            RelationshipSlot::A => {
                                panel.a = Some(id);
                                panel.query_a.clear();
                            }
                            RelationshipSlot::B => {
                                panel.b = Some(id);
                                panel.query_b.clear();
                            }
                        }
                    }
                }
            }
            RelationshipAction::Swap => {
                if let Some(panel) = &mut self.relationship {
                    std::mem::swap(&mut panel.a, &mut panel.b);
                    std::mem::swap(&mut panel.query_a, &mut panel.query_b);
                }
            }
            RelationshipAction::Choose(i) => {
                if let Some(panel) = &mut self.relationship {
                    let paths = match &panel.result {
                        Some((_, Ok(s))) => s.paths.len(),
                        _ => 0,
                    };
                    if i < paths {
                        panel.active = i;
                    }
                }
            }
            RelationshipAction::Jump(id) => self.jump_to(id),
            RelationshipAction::FitPath => self.fit_path_requested = true,
            RelationshipAction::Clear => {
                if let Some(panel) = &mut self.relationship {
                    *panel = RelationshipPanel::default();
                }
                self.fit_path_requested = false;
            }
        }
        self.refresh_relationship();
    }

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
        self.ensure_visible(id);
        self.selected = Some(id);
        self.center_requested = Some(id);
    }

    /// Whether the inspector's egui text-undo stacks must be cleared before
    /// showing `id`: true once after every selection change and every
    /// document change that did not come from typing.
    fn take_text_undo_reset(&mut self, id: PersonId) -> bool {
        let key = (id, self.text_undo_epoch);
        if self.text_undo_seen == Some(key) {
            return false;
        }
        self.text_undo_seen = Some(key);
        true
    }

    /// Moves the selection by keyboard; returns the newly selected person.
    fn navigate(&mut self, nav: Nav) -> Option<PersonId> {
        let next = navigate(&self.doc, &self.layout, self.selected, nav)?;
        self.selected = Some(next);
        self.reveal_requested = Some(next);
        Some(next)
    }

    // ----- UI ------------------------------------------------------------

    fn update_title(&mut self, ctx: &egui::Context) {
        let name = if self.sample_tree {
            lineage_core::SAMPLE_TITLE.into()
        } else {
            self.path
                .as_deref()
                .map(display_file)
                .unwrap_or_else(|| "Untitled".into())
        };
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
        if ctx.input_mut(|i| i.consume_shortcut(&sc(Modifiers::COMMAND, Key::F))) {
            self.focus_search = true;
        }
        if ctx.input_mut(|i| i.consume_shortcut(&sc(shift_cmd, Key::L))) {
            self.toggle_theme();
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
        // Flush the typing session first (formatting a place or date field) so a
        // no-op session can't fake unsaved changes.
        self.end_text_edit_on_blur();
        if self.is_modified() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_discard = Some(PendingAction::Quit);
        }
    }

    /// The ribbon: an always-visible tab bar (tabs, search, collapse
    /// button) above the active tab's groups of commands.
    fn ribbon(&mut self, ui: &mut egui::Ui) {
        #[cfg(test)]
        {
            self.ribbon_layout = RibbonLayout::default();
        }
        let pal = self.palette();
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 3))
            .show(ui, |ui| self.ribbon_tab_bar(ui, pal));
        if self.ribbon.body_visible() {
            let body = egui::Frame::new()
                .fill(pal.ribbon_body)
                .inner_margin(egui::Margin {
                    left: 8,
                    right: 8,
                    top: 5,
                    bottom: 3,
                })
                .show(ui, |ui| {
                    // Groups fill the bar at normal widths; the body
                    // scrolls sideways when the window is too narrow.
                    let avail = ui.available_width();
                    let _scroll = egui::ScrollArea::horizontal()
                        .id_salt("ribbon_body_scroll")
                        .auto_shrink([false, true])
                        .show(ui, |ui| self.ribbon_body(ui, pal, avail));
                    #[cfg(test)]
                    {
                        self.ribbon_layout.body_scroll = Some(RibbonScroll {
                            viewport: _scroll.inner_rect,
                            content_width: _scroll.content_size.x,
                            offset: _scroll.state.clamped_offset().x,
                        });
                    }
                })
                .response
                .rect;
            ui.painter().hline(
                body.x_range(),
                body.bottom(),
                Stroke::new(1.0, pal.ribbon_divider),
            );
            #[cfg(test)]
            {
                self.ribbon_layout.body = Some(body);
            }
        }
    }

    fn ribbon_tab_bar(&mut self, ui: &mut egui::Ui, pal: &'static Palette) {
        ui.horizontal(|ui| {
            for tab in RibbonTab::ALL {
                let active = tab == self.ribbon.tab;
                let text = egui::RichText::new(tab.label());
                let text = if active {
                    text.strong().color(pal.text)
                } else {
                    text.color(pal.ribbon_label)
                };
                let hover = if active && self.ribbon.body_visible() {
                    "Click again to collapse the ribbon"
                } else if active {
                    "Click again to expand the ribbon"
                } else {
                    "Show this ribbon tab"
                };
                let resp = ui
                    .add(
                        egui::Button::new(text)
                            .frame(false)
                            .min_size(vec2(56.0, 22.0)),
                    )
                    .on_hover_text(hover);
                if active {
                    let r = resp.rect;
                    if self.ribbon.body_visible() {
                        ui.painter().rect_filled(
                            Rect::from_min_max(r.left_top(), pos2(r.right(), r.bottom() + 3.0)),
                            CornerRadius {
                                nw: 4,
                                ne: 4,
                                sw: 0,
                                se: 0,
                            },
                            pal.ribbon_body,
                        );
                        // Repaint the label on top of the tab fill.
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            tab.label(),
                            egui::TextStyle::Button.resolve(ui.style()),
                            pal.text,
                        );
                    }
                    ui.painter().hline(
                        (r.left() + 10.0)..=(r.right() - 10.0),
                        r.bottom() - 1.0,
                        Stroke::new(2.0, pal.ribbon_accent),
                    );
                }
                if resp.clicked() {
                    self.ribbon.click_tab(tab);
                }
                #[cfg(test)]
                self.ribbon_layout.tabs.push((tab, resp.rect));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let resp = ribbon_chevron(ui, pal, self.ribbon.body_visible());
                if resp.clicked() {
                    self.ribbon.toggle_collapsed();
                }
                #[cfg(test)]
                {
                    self.ribbon_layout.collapse = Some(resp.rect);
                }
                ui.add_space(4.0);
                self.search_controls(ui);
            });
        });
    }

    /// The search field and its result navigation, laid out right to left.
    fn search_controls(&mut self, ui: &mut egui::Ui) {
        if !self.search.trim().is_empty() {
            let n = self.search_results.len();
            if n == 0 {
                ui.label("No matches");
            } else {
                let next = ui.small_button("▶").on_hover_text("Next match");
                let prev = ui.small_button("◀").on_hover_text("Previous match");
                if next.clicked() {
                    self.goto_result(1);
                }
                if prev.clicked() {
                    self.goto_result(-1);
                }
                #[cfg(test)]
                {
                    self.ribbon_layout.search_nav = vec![next.rect, prev.rect];
                }
                ui.label(format!("{} of {n}", self.search_index + 1));
            }
        }
        // Full width normally; at narrow windows it gives way so the tabs,
        // match navigation and collapse button all stay on screen.
        let frame_pad = 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x;
        let width = (ui.available_width() - frame_pad).clamp(SEARCH_MIN_WIDTH, SEARCH_WIDTH);
        let resp = ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .id(search_id())
                .hint_text(SEARCH_HINT)
                .desired_width(width),
        );
        #[cfg(test)]
        {
            self.ribbon_layout.search = Some(resp.rect);
        }
        if std::mem::take(&mut self.focus_search) {
            resp.request_focus();
        }
        if resp.changed() {
            self.search_index = 0;
            self.refresh_search();
            if !self.search_results.is_empty() {
                self.goto_result(0);
            }
            // The match count left of the field was drawn before the edit.
            ui.ctx().request_repaint();
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let shift = ui.input(|i| i.modifiers.shift);
            self.goto_result(if shift { -1 } else { 1 });
            resp.request_focus();
        }
    }

    /// The active tab's groups, side by side. `avail` is the visible
    /// width: when the groups' natural width is smaller they grow to fill
    /// it (each keeps its controls centred), otherwise they keep their
    /// natural size and the surrounding scroll area scrolls.
    fn ribbon_body(&mut self, ui: &mut egui::Ui, pal: &'static Palette, avail: f32) {
        let groups = self.ribbon.tab.visible_groups(&self.modules);
        let button_font = egui::TextStyle::Button.resolve(ui.style());
        let label_font = egui::TextStyle::Small.resolve(ui.style());
        let measure = |text: &str, font: &FontId| {
            ui.painter()
                .layout_no_wrap(text.into(), font.clone(), pal.text)
                .size()
        };
        let (theme, zoom) = (self.theme, self.camera.zoom);
        let plans: Vec<GroupPlan> = groups
            .iter()
            .map(|g| {
                let (content, items) = layout_group(g.items, |item, size| {
                    let label = ribbon_item_label(item, theme, zoom);
                    ribbon_item_width(item, size, measure(&label, &button_font).x)
                });
                let label = measure(g.label, &label_font);
                GroupPlan {
                    content,
                    natural: content.max(label.x) + 2.0 * RIBBON_GROUP_PAD,
                    items,
                    label_height: label.y,
                }
            })
            .collect();
        let label_height = plans.iter().map(|p| p.label_height).fold(0.0, f32::max);
        let natural_sum: f32 = plans.iter().map(|p| p.natural).sum();
        let dividers = RIBBON_DIVIDER_WIDTH * plans.len().saturating_sub(1) as f32;
        // Whole points, so a filled body never overflows into a scroll.
        let extra = (avail.floor() - natural_sum - dividers).max(0.0);
        let height = RIBBON_TOOL_HEIGHT + RIBBON_LABEL_GAP + label_height + 1.0;
        let (body, _) =
            ui.allocate_exact_size(vec2(natural_sum + dividers + extra, height), Sense::hover());

        let mut chosen = None;
        let mut x = body.left();
        for (gi, (group, plan)) in groups.iter().zip(&plans).enumerate() {
            if gi > 0 {
                let slot =
                    Rect::from_min_size(pos2(x, body.top()), vec2(RIBBON_DIVIDER_WIDTH, height));
                ui.painter().vline(
                    slot.center().x,
                    (slot.top() + 2.0)..=(slot.bottom() - 1.0),
                    Stroke::new(1.0, pal.ribbon_divider),
                );
                #[cfg(test)]
                self.ribbon_layout.dividers.push(slot);
                x += RIBBON_DIVIDER_WIDTH;
            }
            // Spare width is shared out in proportion to each group's size.
            let width = plan.natural + extra * plan.natural / natural_sum.max(1.0);
            let rect = Rect::from_min_size(pos2(x, body.top()), vec2(width, height));
            x += width;
            let origin = pos2(rect.center().x - plan.content / 2.0, rect.top());
            let mut segments: Vec<Rect> = Vec::new();
            for (ii, &(item, size, at)) in plan.items.iter().enumerate() {
                let at = at.translate(origin.to_vec2());
                let id = ui.scope_id().with(("ribbon_item", group.label, ii));
                if let Some(action) = self.ribbon_item(ui, item, size, at, id, pal) {
                    chosen = Some(action);
                }
                if size == ItemSize::Compact {
                    match segments.last_mut() {
                        Some(last) if (last.right() - at.left()).abs() < 0.5 => {
                            *last = last.union(at)
                        }
                        _ => segments.push(at),
                    }
                }
            }
            // A segmented control's outline, over the hover fills.
            for seg in segments {
                ui.painter().rect_stroke(
                    seg,
                    CornerRadius::same(4),
                    Stroke::new(1.0, pal.ribbon_divider),
                    StrokeKind::Inside,
                );
            }
            let label_top = rect.top() + RIBBON_TOOL_HEIGHT + RIBBON_LABEL_GAP;
            let _label = ui.painter().text(
                pos2(rect.center().x, label_top),
                Align2::CENTER_TOP,
                group.label,
                label_font.clone(),
                pal.ribbon_label,
            );
            #[cfg(test)]
            {
                self.ribbon_layout.groups.push((group.label, rect));
                self.ribbon_layout.group_labels.push((group.label, _label));
            }
        }
        if let Some(action) = chosen {
            self.ribbon_action(ui.ctx(), action);
        }
    }

    /// Draws one ribbon control at `rect`. Plain buttons return their menu
    /// command, run after the body is drawn; the rest act directly.
    fn ribbon_item(
        &mut self,
        ui: &mut egui::Ui,
        item: RibbonItem,
        size: ItemSize,
        rect: Rect,
        id: egui::Id,
        pal: &'static Palette,
    ) -> Option<MenuAction> {
        let label = ribbon_item_label(item, self.theme, self.camera.zoom);
        let icon = ribbon_item_icon(item, self.theme);
        let enabled = match item {
            RibbonItem::Action(MenuAction::Undo) => self.history.can_undo(),
            RibbonItem::Action(MenuAction::Redo) => self.history.can_redo(),
            RibbonItem::Action(MenuAction::GoToHome) => self.doc.home_person().is_some(),
            RibbonItem::Focus(FocusMode::All) => true,
            RibbonItem::Focus(_) => self.selected.is_some_and(|id| self.doc.contains(id)),
            RibbonItem::ExpandAll => !self.collapsed.is_empty(),
            RibbonItem::HouseFilter => {
                self.house_filter.is_some() || !self.tree_houses().is_empty()
            }
            _ => true,
        };
        let active = match item {
            RibbonItem::Action(MenuAction::ToggleMinimap) => self.show_minimap,
            RibbonItem::Succession => self.succession,
            RibbonItem::HouseFilter => self.house_filter.is_some(),
            RibbonItem::Focus(mode) => FocusMode::of(self.focus.resolve(&self.doc)) == mode,
            _ => false,
        };
        // Zoom in / out are icon-only in their segmented control.
        let text = match item {
            RibbonItem::Action(MenuAction::ZoomIn | MenuAction::ZoomOut) => None,
            _ => Some(label.as_str()),
        };
        let resp = ribbon_button(ui, id, rect, size, icon, text, &label, enabled, active, pal);
        #[cfg(test)]
        {
            self.ribbon_layout.items.push((label.clone(), resp.rect));
            if resp.has_focus() {
                self.ribbon_layout.focused = Some((label.clone(), resp.rect));
            }
        }
        match item {
            RibbonItem::Action(action) => {
                let resp = resp.on_hover_text(ribbon_action_hint(action, self.theme));
                return resp.clicked().then_some(action);
            }
            RibbonItem::AddPerson => {
                if resp.on_hover_text("Add an unconnected person").clicked() {
                    self.add_unconnected();
                }
            }
            RibbonItem::Focus(mode) => {
                if resp.on_hover_text(mode.hint()).clicked() && !self.modal_open() {
                    self.set_focus_mode(mode);
                }
            }
            RibbonItem::ExpandAll => {
                if resp
                    .on_hover_text("Show every collapsed branch again")
                    .clicked()
                    && !self.modal_open()
                {
                    self.expand_all();
                }
            }
            RibbonItem::Succession => {
                if resp
                    .on_hover_text(
                        "Highlight rulers and the succession line between them; \
                         mark rulers in the Inspector",
                    )
                    .clicked()
                    && !self.modal_open()
                {
                    self.toggle_succession();
                }
            }
            RibbonItem::HouseFilter => {
                let hint = match &self.house_filter {
                    Some(h) => format!("Showing only {h} (and partners); click to change"),
                    None => "Show only one house and the partners of its members".into(),
                };
                let resp = resp
                    .on_hover_text(hint)
                    .on_disabled_hover_text("No one in this tree has a house yet");
                if !self.modal_open() {
                    let houses = self.tree_houses();
                    let current = self.house_filter.clone();
                    let mut chosen = None;
                    #[cfg(test)]
                    let mut menu_rects: Vec<(String, Rect)> = Vec::new();
                    egui::Popup::menu(&resp).show(|ui| {
                        if ui
                            .selectable_label(current.is_none(), "All Houses")
                            .clicked()
                        {
                            chosen = Some(None);
                            ui.close();
                        }
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .max_height(320.0)
                            .show(ui, |ui| {
                                for h in houses.iter() {
                                    let on = current.as_deref().is_some_and(|c| {
                                        lineage_core::normalize_house(c)
                                            == lineage_core::normalize_house(h)
                                    });
                                    let r = ui.selectable_label(on, h);
                                    #[cfg(test)]
                                    menu_rects.push((h.clone(), r.rect));
                                    if r.clicked() {
                                        chosen = Some(Some(h.clone()));
                                        ui.close();
                                    }
                                }
                            });
                    });
                    #[cfg(test)]
                    {
                        self.ribbon_layout.house_menu = menu_rects;
                    }
                    if let Some(choice) = chosen {
                        self.set_house_filter(choice);
                    }
                }
            }
            RibbonItem::ZoomLevel => {
                if resp.on_hover_text("Current zoom; click for 100%").clicked() {
                    self.request_zoom(1.0 / self.camera.zoom.max(f32::EPSILON));
                }
            }
            RibbonItem::ExportImage => {
                let resp = resp.on_hover_text("Save the whole tree as a PNG, SVG or PDF image");
                egui::Popup::menu(&resp).show(|ui| {
                    for (format, hint) in [
                        (ExportFormat::Png, "Raster image of the whole tree"),
                        (ExportFormat::Svg, "Scalable vector image of the whole tree"),
                        (
                            ExportFormat::Pdf,
                            "Single-page vector PDF of the whole tree",
                        ),
                    ] {
                        let label = format!("Export {}…", format.extension().to_ascii_uppercase());
                        if ui.button(label).on_hover_text(hint).clicked() {
                            ui.close();
                            self.image_export_dialog(format);
                        }
                    }
                });
            }
            RibbonItem::Settings => {
                let resp = resp.on_hover_text("App preferences");
                egui::Popup::menu(&resp).show(|ui| {
                    let mut on = self.auto_format_places;
                    if ui
                        .checkbox(&mut on, "Auto-format places and dates")
                        .on_hover_text(
                            "When you leave a field, tidy a place's spacing and \
                             capitalisation and write an unambiguous date in standard \
                             form (15 Feb 1944, Abt 1920)",
                        )
                        .changed()
                    {
                        self.toggle_auto_format_places();
                    }
                    let _portraits = ui.checkbox(
                        &mut self.show_portraits,
                        MenuAction::TogglePortraits.title(),
                    );
                    #[cfg(test)]
                    {
                        self.ribbon_layout.portraits_setting = Some(_portraits.rect);
                    }
                });
            }
        }
        None
    }

    /// Runs a ribbon button's command like the old toolbar did: Undo/Redo
    /// act on the tree's history directly (a click takes focus from any
    /// text field), everything else goes through the menu dispatcher.
    /// Ignored while a modal dialog is open, like the menu and shortcuts.
    fn ribbon_action(&mut self, ctx: &egui::Context, action: MenuAction) {
        if self.modal_open() {
            return;
        }
        match action {
            MenuAction::Undo => self.undo(),
            MenuAction::Redo => self.redo(),
            other => self.dispatch(ctx, other),
        }
    }

    /// Applies a "Name parts" button as its own undo step.
    fn apply_name_action(&mut self, id: PersonId, action: NameAction) {
        let r = self.mutate(|d| {
            let data = d
                .person_data_mut(id)
                .ok_or(lineage_core::TreeError::UnknownPerson(id))?;
            match action {
                NameAction::ResetParts => data.clear_name_override(),
                NameAction::NameFromParts => data.name = data.name_parts.display(),
            }
            Ok::<_, lineage_core::TreeError>(())
        });
        if r.is_ok() {
            self.history.drop_last_if_unchanged(&self.doc);
            // Not typing: the part fields show new text.
            self.text_undo_epoch += 1;
            self.revision += 1;
            self.refresh_search();
        }
    }

    fn attach_portrait(&mut self, id: PersonId, path: &Path) {
        self.end_text_edit_on_blur();
        let before = self.doc.clone();
        match self.portrait_store.attach(&mut self.doc, id, path) {
            Ok(()) => {
                self.history.record(before, self.selected);
                self.status = "Portrait attached".into();
            }
            Err(e) => self.error = Some(format!("Could not attach portrait:\n{e}")),
        }
    }

    fn clear_portrait(&mut self, id: PersonId) {
        if self.doc.person(id).is_some_and(|p| p.portrait.is_some()) {
            let result = self.mutate(|doc| doc.set_portrait(id, None));
            if result.is_ok() {
                self.status = "Portrait cleared".into();
            }
        }
    }

    fn inspector_portrait(&mut self, ui: &mut egui::Ui, id: PersonId) {
        let Some(person) = self.doc.person(id) else {
            return;
        };
        let reference = person.portrait.as_deref();
        let thumbnail =
            reference.and_then(|path| self.thumbnails.get(ui.ctx(), &self.portrait_store, path));
        if reference.is_some() && thumbnail.is_none() {
            ui.label("Portrait missing or unreadable");
        } else {
            let (slot, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
            if let Some((texture, size)) = thumbnail {
                ui.painter()
                    .image(texture, fit_image(slot, size), PORTRAIT_UV, Color32::WHITE);
            } else {
                paint_placeholder(ui.painter(), slot, person.data.sex, self.theme);
            }
        }
        let attach_label = if reference.is_some() && thumbnail.is_none() {
            "Re-link Portrait…"
        } else {
            "Attach Portrait…"
        };
        let has_reference = reference.is_some();
        ui.horizontal_wrapped(|ui| {
            let attach = ui.button(attach_label);
            let clear = has_reference.then(|| ui.button("Clear Portrait"));
            #[cfg(test)]
            {
                self.portrait_controls
                    .push((attach_label, attach.rect, ui.clip_rect()));
                if let Some(response) = &clear {
                    self.portrait_controls
                        .push(("Clear Portrait", response.rect, ui.clip_rect()));
                }
            }
            if attach.clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(attach_label)
                    .add_filter("Portrait images", &["png", "jpg", "jpeg"])
                    .pick_file()
                {
                    self.attach_portrait(id, &path);
                }
            } else if clear.is_some_and(|r| r.clicked()) {
                self.clear_portrait(id);
            }
        });
    }

    fn inspector(&mut self, ui: &mut egui::Ui) {
        #[cfg(test)]
        self.portrait_controls.clear();
        ui.heading("Inspector");
        ui.separator();
        let Some(id) = self.selected.filter(|id| self.doc.contains(*id)) else {
            ui.label("Select a person on the canvas to edit them.");
            ui.add_space(8.0);
            ui.label(format!("{} people in tree", self.doc.len()));
            return;
        };

        self.inspector_portrait(ui, id);
        ui.add_space(4.0);

        if self.take_text_undo_reset(id) {
            clear_text_undo(ui.ctx(), &self.doc.partners_of(id));
        }

        let places = self.place_completer();
        let houses = self.tree_houses();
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
            let mut sex = data.sex;
            let mut _sex_rects = (Rect::NOTHING, Vec::new());
            egui::Grid::new("person_fields")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Name");
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut data.name)
                            .id(TextField::Name.widget_id())
                            .desired_width(f32::INFINITY),
                    );
                    if focus_name {
                        r.request_focus();
                    }
                    track(&r, TextField::Name);
                    ui.end_row();
                    ui.label("Sex / Gender");
                    let r = egui::ComboBox::from_id_salt("person_sex")
                        .selected_text(sex.label())
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            for option in lineage_core::Sex::ALL {
                                let r = ui.selectable_value(&mut sex, option, option.label());
                                _sex_rects.1.push((option, r.rect));
                            }
                        });
                    _sex_rects.0 = r.response.rect;
                    ui.end_row();
                    ui.label("Born");
                    let r = date_field(ui, &mut data.birth, TextField::Birth);
                    track(&r, TextField::Birth);
                    ui.end_row();
                    ui.label("Birth place");
                    let r = place_field(ui, &mut data.birth_place, TextField::BirthPlace, &places);
                    track(&r, TextField::BirthPlace);
                    ui.end_row();
                    ui.label("Died");
                    let r = date_field(ui, &mut data.death, TextField::Death);
                    track(&r, TextField::Death);
                    ui.end_row();
                    ui.label("Death place");
                    let r = place_field(ui, &mut data.death_place, TextField::DeathPlace, &places);
                    track(&r, TextField::DeathPlace);
                    ui.end_row();
                });
            let mut ruler_toggle = None;
            if self.modules.has(dynasty::INSPECTOR) {
                let (toggle, _ruler_box) = dynasty_fields(ui, &mut data, &houses, &mut track);
                ruler_toggle = toggle;
                #[cfg(test)]
                {
                    self.ruler_checkbox = Some(_ruler_box);
                }
            } else {
                #[cfg(test)]
                {
                    self.ruler_checkbox = None;
                }
            }
            let mut name_action = None;
            let header = egui::CollapsingHeader::new("Name parts")
                .id_salt("name_parts")
                .open(Some(self.name_parts_open))
                .show(ui, |ui| {
                    name_action = name_parts_fields(ui, &mut data, &mut track);
                });
            if header.header_response.clicked() {
                self.name_parts_open = !self.name_parts_open;
            }
            ui.label("Notes");
            let r = ui.add(
                egui::TextEdit::multiline(&mut data.notes)
                    .id(TextField::Notes.widget_id())
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            track(&r, TextField::Notes);
            if let Some(field) = edited {
                self.edit_text(id, field, data);
            } else if let Some(action) = name_action {
                self.apply_name_action(id, action);
            } else if let Some(ruler) = ruler_toggle {
                self.set_ruler(id, ruler);
            } else if sex != data.sex {
                self.set_sex(id, sex);
            }
            #[cfg(test)]
            {
                self.sex_combo = Some(_sex_rects);
            }
        }

        ui.add_space(8.0);
        self.home_person_controls(ui, id);
        let parents = self.doc.parents_of(id);
        ui.horizontal_wrapped(|ui| {
            let can_parent = parents.len() < MAX_PARENTS;
            if ui
                .add_enabled(can_parent, egui::Button::new("+ Add Parent"))
                .on_disabled_hover_text("Already has two parents")
                .clicked()
            {
                self.begin_add_parent(id);
            }
            if ui.button("+ Add Partner").clicked() {
                let r = self.mutate(|d| d.add_partner(id, PersonData::named("New partner")));
                self.apply_add(r);
            }
            if ui
                .button("+ Add Child")
                .on_hover_text("If this person has partners, you choose the other parent")
                .clicked()
            {
                self.begin_add_child(id);
            }
        });
        ui.add_space(4.0);
        if ui
            .add(egui::Button::new(
                egui::RichText::new("Delete").color(self.palette().danger),
            ))
            .clicked()
        {
            self.confirm_delete = Some(id);
        }
        self.refresh_view();
        if self.view.collapsible.contains(&id) {
            let label = if self.view.is_collapsed(id) {
                format!(
                    "Expand descendants (+{})",
                    self.view.hidden_descendants_of(id)
                )
            } else {
                "Collapse descendants".into()
            };
            if ui
                .button(label)
                .on_hover_text(
                    "Hide or show this person's descendants on the canvas; the tree \
                     itself is not changed",
                )
                .clicked()
            {
                self.toggle_collapsed(id);
            }
        }

        ui.add_space(12.0);
        ui.separator();
        let groups = [
            ("Parents", LinkKind::Parent, self.doc.parents_of(id)),
            ("Partners", LinkKind::Partner, self.doc.partners_of(id)),
            ("Children", LinkKind::Child, self.doc.children_of(id)),
        ];
        let mut unlink = None;
        let mut marriage_edit = None;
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
                if kind == LinkKind::Partner {
                    if let Some(edit) = self.marriage_fields(ui, id, rid) {
                        marriage_edit = Some(edit);
                    }
                }
            }
            ui.add_space(4.0);
        }
        if let Some((rid, field, data)) = marriage_edit {
            self.edit_marriage(id, rid, field, data);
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

    /// Marriage date and place of `id` and `partner`, indented under the
    /// partner's row. Returns the edited details and field, if any changed.
    fn marriage_fields(
        &mut self,
        ui: &mut egui::Ui,
        id: PersonId,
        partner: PersonId,
    ) -> Option<(PersonId, TextField, MarriageData)> {
        // Edit a copy, as for the person fields above.
        let mut data = self.doc.marriage(id, partner)?.clone();
        let places = self.place_completer();
        let mut edited = None;
        ui.indent(("marriage", partner), |ui| {
            egui::Grid::new(("marriage_fields", partner))
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    let fields = [
                        ("Married", TextField::MarriageDate(partner), &mut data.date),
                        ("Place", TextField::MarriagePlace(partner), &mut data.place),
                    ];
                    for (label, field, text) in fields {
                        ui.label(label);
                        let r = if field.is_place() {
                            place_field(ui, text, field, &places)
                        } else {
                            date_field(ui, text, field)
                        };
                        if r.changed() {
                            edited = Some(field);
                        }
                        if r.has_focus() {
                            self.text_focus = Some((id, field));
                        }
                        ui.end_row();
                    }
                });
        });
        edited.map(|field| (partner, field, data))
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        self.refresh_view();
        let canvas = ui.available_rect_before_wrap();
        #[cfg(test)]
        {
            self.canvas_layout = CanvasLayout {
                canvas: Some(canvas),
                ..Default::default()
            };
        }
        let resp = ui.allocate_rect(canvas, Sense::click_and_drag());
        let painter = ui.painter_at(canvas);
        let pal = self.palette();
        painter.rect_filled(canvas, 0.0, pal.canvas_bg);
        let highlight = self.relationship_highlight();
        let succession = (self.succession && self.modules.has(dynasty::SUCCESSION))
            .then(|| self.succession_highlight());
        let features = self.card_features();

        // --- camera requests
        if self.fit_requested && canvas.width() > 1.0 {
            if self.layout.nodes.is_empty() {
                self.camera = Camera::default();
            } else {
                self.camera.fit(canvas, self.layout.bounds, FIT_MARGIN);
            }
            self.fit_requested = false;
        }
        if self.fit_path_requested && canvas.width() > 1.0 {
            self.fit_path_requested = false;
            if let Some(bounds) = highlight.as_ref().and_then(|h| {
                h.people
                    .iter()
                    .filter_map(|id| self.layout.rect(*id))
                    .reduce(|a, b| a.union(&b))
            }) {
                self.camera.fit(canvas, bounds, FIT_MARGIN);
            }
        }
        if let Some(id) = self.center_requested.take() {
            if let Some(r) = self.layout.rect(id) {
                self.camera.center_on(r);
            }
        }
        if let Some(factor) = self.zoom_requested.take() {
            self.camera.zoom_at(canvas, canvas.center(), factor);
        }
        self.glide_camera(ui.ctx());

        // --- input: pan / zoom / select
        if resp.dragged() {
            self.pan_target = None;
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
        if resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                if let Some(id) = self.badge_at(canvas, pos) {
                    self.toggle_collapsed(id);
                } else {
                    let w = self.camera.to_world(canvas, pos);
                    self.selected = self.layout.hit_test(w.x, w.y);
                }
            }
        }
        if resp.has_focus() && !self.modal_open() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    resp.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                )
            });
            self.canvas_keys(ui, canvas);
        }
        if let Some(id) = self.reveal_requested.take() {
            if let Some(r) = self.layout.rect(id) {
                if !canvas.contains_rect(self.camera.rect_to_screen(canvas, r)) {
                    let (cx, cy) = r.center();
                    self.camera.center = pos2(cx, cy);
                }
            }
        }

        // --- empty state
        #[cfg(test)]
        self.welcome_buttons.clear();
        if self.doc.is_empty() {
            if self.welcome_dismissed {
                painter.text(
                    canvas.center() - vec2(0.0, 20.0),
                    Align2::CENTER_CENTER,
                    "This tree is empty",
                    FontId::proportional(20.0),
                    pal.weak_text,
                );
                let btn =
                    Rect::from_center_size(canvas.center() + vec2(0.0, 20.0), vec2(160.0, 32.0));
                if ui.put(btn, egui::Button::new("Add first person")).clicked() {
                    self.add_unconnected();
                }
            } else if let Some(action) = self.welcome_card(ui, canvas, pal) {
                self.apply_welcome(action);
            }
            return;
        }
        if self.sample_tree {
            self.sample_banner(ui, canvas, pal);
        }

        let cam = self.camera;
        let z = cam.zoom;
        let line = Stroke::new((1.5 * z).clamp(1.0, 3.0), pal.connector);
        let path_line = Stroke::new((3.0 * z).clamp(2.0, 5.0), pal.path_highlight);
        let succession_line = Stroke::new((3.0 * z).clamp(2.0, 5.0), pal.succession);
        let mut succession_segments: Vec<[Pos2; 2]> = Vec::new();
        let to_s = |r: lineage_core::Rect| cam.rect_to_screen(canvas, r);
        // Connectors of the relationship path, drawn over the others.
        let mut path_segments: Vec<[Pos2; 2]> = Vec::new();
        // Viewport culling: only cards and connectors whose world bounds
        // meet the visible world rect are painted or have text laid out,
        // so a 10,000-person tree costs what the visible part costs.
        let view = cam.visible_world(canvas, CULL_MARGIN_PX);

        // --- edges: partners
        for (a, b) in self.doc.partner_links() {
            let (Some(ra), Some(rb)) = (self.layout.rect(a), self.layout.rect(b)) else {
                continue;
            };
            // The connector (straight or diagonal) lies within both cards'
            // bounding box.
            if !ra.union(&rb).intersects(&view) {
                continue;
            }
            #[cfg(test)]
            {
                self.canvas_layout.painted_partner_links += 1;
            }
            let (sa, sb) = (to_s(ra), to_s(rb));
            let (l, r) = if sa.center().x <= sb.center().x {
                (sa, sb)
            } else {
                (sb, sa)
            };
            let segment = if (sa.center().y - sb.center().y).abs() < 0.5 {
                let y = l.center().y;
                [pos2(l.right(), y), pos2(r.left(), y)]
            } else {
                [l.center(), r.center()]
            };
            painter.line_segment(segment, line);
            if highlight
                .as_ref()
                .is_some_and(|h| h.partners.contains(&(a, b)))
            {
                path_segments.push(segment);
            }
        }

        // --- edges: parent → child buses, one lane per junction
        let to_p = |(x, y): (f32, f32)| cam.to_screen(canvas, pos2(x, y));
        for j in &self.layout.junctions {
            if !junction_bounds(&self.layout, j).is_some_and(|b| b.intersects(&view)) {
                continue;
            }
            #[cfg(test)]
            {
                self.canvas_layout.painted_junctions += 1;
            }
            let bus_y = cam.to_screen(canvas, pos2(0.0, j.bus_y)).y;
            let tops: Vec<Pos2> = j
                .children
                .iter()
                .filter_map(|c| self.layout.rect(*c).map(to_s))
                .map(|r| r.center_top())
                .collect();
            let drops: Vec<Pos2> = j.drops.iter().copied().map(to_p).collect();
            let (lo, hi) = drops
                .iter()
                .chain(&tops)
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                    (lo.min(p.x), hi.max(p.x))
                });
            if !lo.is_finite() {
                continue;
            }
            for d in &drops {
                painter.line_segment([*d, pos2(d.x, bus_y)], line);
            }
            if hi > lo {
                painter.line_segment([pos2(lo, bus_y), pos2(hi, bus_y)], line);
            }
            for t in &tops {
                painter.line_segment([pos2(t.x, bus_y), *t], line);
            }
            if let Some(h) = &highlight {
                path_segments.extend(
                    path_junction_segments(&self.layout, j, &h.parent_child)
                        .into_iter()
                        .map(|[p, q]| [to_p(p), to_p(q)]),
                );
            }
            if let Some(sh) = &succession {
                succession_segments.extend(
                    path_junction_segments(&self.layout, j, &sh.parent_child)
                        .into_iter()
                        .map(|[p, q]| [to_p(p), to_p(q)]),
                );
            }
        }
        #[cfg(test)]
        {
            self.canvas_layout.succession_segments = succession_segments.len();
        }
        for segment in succession_segments {
            painter.line_segment(segment, succession_line);
        }
        for segment in path_segments {
            painter.line_segment(segment, path_line);
        }

        // --- nodes
        let hits: std::collections::BTreeSet<PersonId> =
            self.search_results.iter().copied().collect();
        let name_font = FontId::proportional((card::NAME_SIZE * z).max(1.0));
        let date_font = FontId::proportional((card::DATE_SIZE * z).max(1.0));
        let subtitle_font = FontId::proportional((card::SUBTITLE_SIZE * z).max(1.0));
        let radius = CornerRadius::same((8.0 * z).clamp(0.0, 255.0) as u8);
        let hover_world = resp.hover_pos().map(|p| cam.to_world(canvas, p));
        let hovered = hover_world.and_then(|w| self.layout.hit_test(w.x, w.y));
        for person in self.doc.people() {
            let Some(world) = self.layout.rect(person.id) else {
                continue;
            };
            if !world.intersects(&view) {
                continue;
            }
            let is_home = self.doc.home_person() == Some(person.id);
            #[cfg(test)]
            self.canvas_layout.painted_cards.push(person.id);
            let r = to_s(world);
            let selected = self.selected == Some(person.id);
            let is_hit = hits.contains(&person.id);
            let on_path = highlight
                .as_ref()
                .is_some_and(|h| h.people.contains(&person.id));
            let fill = if selected {
                pal.card_selected
            } else if hovered == Some(person.id) {
                pal.card_hover
            } else {
                pal.card_fill
            };
            let in_succession = succession.as_ref().and_then(|sh| {
                if sh.rulers.contains(&person.id) {
                    Some(3.0)
                } else if sh.people.contains(&person.id) {
                    Some(2.0)
                } else {
                    None
                }
            });
            let stroke = if selected {
                Stroke::new(2.5, pal.selection_stroke)
            } else if on_path {
                Stroke::new(3.0, pal.path_highlight)
            } else if is_hit {
                Stroke::new(2.0, pal.search_hit)
            } else if let Some(w) = in_succession {
                Stroke::new(w, pal.succession)
            } else {
                Stroke::new(1.0, pal.card_border)
            };
            painter.rect(r, radius, fill, stroke, StrokeKind::Inside);
            #[cfg(test)]
            if in_succession.is_some() {
                self.canvas_layout.succession_cards.push(person.id);
            }
            if let Some(i) =
                lineage_core::house_color_index(&person.data.house).filter(|_| features.dynasty)
            {
                let color = pal.house_accents[i];
                let bar = Rect::from_min_max(
                    r.min,
                    pos2(
                        (r.left() + card::HOUSE_BAR_WIDTH * z).min(r.right()),
                        r.bottom(),
                    ),
                );
                let left_radius = CornerRadius {
                    nw: radius.nw,
                    sw: radius.sw,
                    ne: 0,
                    se: 0,
                };
                painter.rect_filled(bar, left_radius, color);
                #[cfg(test)]
                self.canvas_layout.house_bars.push((person.id, bar, color));
            }
            if features.dynasty && person.data.is_ruler {
                let world = self.layout.rect(person.id).expect("laid out above");
                let parts = card::crown_parts(world.right(), world.y);
                let mut bounds = Rect::NOTHING;
                for part in parts {
                    let pts: Vec<Pos2> = part
                        .into_iter()
                        .map(|(x, y)| cam.to_screen(canvas, pos2(x, y)))
                        .collect();
                    for p in &pts {
                        bounds.extend_with(*p);
                    }
                    painter.add(egui::Shape::convex_polygon(pts, pal.crown, Stroke::NONE));
                }
                #[cfg(test)]
                self.canvas_layout.crowns.push((person.id, bounds));
                let _ = bounds;
            }
            if is_home {
                // The star sits in the card's top-left corner and scales
                // with the card; the name keeps clear of it (see
                // `card::HOME_NAME_INSET`).
                let (cx, cy) = card::HOME_STAR_CENTRE;
                let center = r.left_top() + vec2(cx, cy) * z;
                painter.add(egui::Shape::convex_polygon(
                    star_points(center, card::HOME_STAR_RADIUS * z),
                    pal.crown,
                    Stroke::new(1.0, pal.card_border),
                ));
                #[cfg(test)]
                self.canvas_layout.home_stars.push(person.id);
            }
            if z >= CARD_TEXT_MIN_ZOOM {
                let text_color = if selected {
                    pal.selected_text
                } else {
                    pal.text
                };
                let text_area =
                    if self.show_portraits {
                        let (slot, text) = card_regions(r, z);
                        if let Some((texture, size)) = person.portrait.as_deref().and_then(|path| {
                            self.thumbnails.get(ui.ctx(), &self.portrait_store, path)
                        }) {
                            let image = fit_image(slot, size);
                            painter.image(texture, image, PORTRAIT_UV, Color32::WHITE);
                            #[cfg(test)]
                            self.canvas_layout.portraits.push((person.id, image));
                        } else {
                            paint_placeholder(&painter, slot, person.data.sex, self.theme);
                        }
                        text
                    } else {
                        r
                    };
                // A portrait slot always shifts text past the home star.
                let text = card_text(
                    ui.ctx(),
                    person,
                    text_area.width() / z,
                    z,
                    CardFeatures {
                        home: is_home && !self.show_portraits,
                        ..features
                    },
                );
                let _name_rect = painter.text(
                    text_area.center() + vec2(0.0, text.name_offset() * z),
                    Align2::CENTER_CENTER,
                    &text.name,
                    name_font.clone(),
                    text_color,
                );
                #[cfg(test)]
                if self.show_portraits {
                    self.canvas_layout
                        .portrait_card_text
                        .push((person.id, _name_rect));
                }
                if let Some(sub) = &text.subtitle {
                    let _sub_rect = painter.text(
                        text_area.center() + vec2(0.0, text.subtitle_offset() * z),
                        Align2::CENTER_CENTER,
                        sub,
                        subtitle_font.clone(),
                        subtitle_color(pal, selected),
                    );
                    #[cfg(test)]
                    self.canvas_layout
                        .subtitles
                        .push((person.id, sub.clone(), _sub_rect));
                }
                for (line, dy) in text.dates.iter().zip(text.date_offsets()) {
                    let _date_rect = painter.text(
                        text_area.center() + vec2(0.0, dy * z),
                        Align2::CENTER_CENTER,
                        line,
                        date_font.clone(),
                        pal.weak_text,
                    );
                    #[cfg(test)]
                    if self.show_portraits {
                        self.canvas_layout
                            .portrait_card_text
                            .push((person.id, _date_rect));
                    }
                }
            }
        }

        // --- collapse badges: "−" on hover / selection, "+N" while collapsed
        let hover_badge = resp.hover_pos().and_then(|p| self.badge_at(canvas, p));
        if z >= CARD_TEXT_MIN_ZOOM {
            for &id in &self.view.collapsible {
                let collapsed = self.view.is_collapsed(id);
                let shown = collapsed
                    || self.selected == Some(id)
                    || hovered == Some(id)
                    || hover_badge == Some(id);
                let Some(b) = self.badge_rect(canvas, id).filter(|_| shown) else {
                    continue;
                };
                if !b.intersects(canvas) {
                    continue;
                }
                let (fill, text, stroke) = badge_colors(pal, collapsed, hover_badge == Some(id));
                painter.rect(
                    b,
                    CornerRadius::same((b.height() / 2.0) as u8),
                    fill,
                    stroke,
                    StrokeKind::Inside,
                );
                painter.text(
                    b.center(),
                    Align2::CENTER_CENTER,
                    self.badge_label(id),
                    FontId::proportional(b.height() * 0.62),
                    text,
                );
                #[cfg(test)]
                self.canvas_layout.badges.push((id, b));
            }
        }

        self.focus_banner(ui, canvas);
        self.minimap(ui, canvas, highlight.as_ref());

        if hovered.is_some() || hover_badge.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        } else if resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    /// Moves the camera part of the way to [`Self::pan_target`].
    fn glide_camera(&mut self, ctx: &egui::Context) {
        let Some(target) = self.pan_target else {
            return;
        };
        let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1);
        let step = target - self.camera.center;
        if step.length() * self.camera.zoom < 0.5 {
            self.camera.center = target;
            self.pan_target = None;
        } else {
            self.camera.center += step * (1.0 - (-dt * MINIMAP_GLIDE_RATE).exp());
            ctx.request_repaint();
        }
    }

    /// Label of a collapse badge: how many people it hides, or "−".
    fn badge_label(&self, id: PersonId) -> String {
        if self.view.is_collapsed(id) {
            format!("+{}", self.view.hidden_descendants_of(id))
        } else {
            "−".into()
        }
    }

    /// Screen rect of `id`'s collapse badge, on the bottom edge of its card.
    fn badge_rect(&self, canvas: Rect, id: PersonId) -> Option<Rect> {
        let card = self.camera.rect_to_screen(canvas, self.layout.rect(id)?);
        let chars = self.badge_label(id).chars().count();
        Some(collapse_badge_rect(card, self.camera.zoom, chars))
    }

    /// The collapsible person whose badge is under `pos`, if badges show.
    fn badge_at(&self, canvas: Rect, pos: Pos2) -> Option<PersonId> {
        if self.camera.zoom < CARD_TEXT_MIN_ZOOM || !canvas.contains(pos) {
            return None;
        }
        self.view
            .collapsible
            .iter()
            .copied()
            .find(|&id| self.badge_rect(canvas, id).is_some_and(|b| b.contains(pos)))
    }

    /// A strip in the canvas corner naming the focus, with "Show All".
    fn focus_banner(&mut self, ui: &mut egui::Ui, canvas: Rect) {
        if !self.view.is_filtered() {
            return;
        }
        let pal = self.palette();
        let shown = format!("{} of {} shown", self.view.visible.len(), self.view.total);
        let mut text = match self.view.focus.anchor() {
            Some(a) => format!(
                "{} of {} · {shown}",
                self.view.focus.label(),
                self.name_of(a)
            ),
            None if self.view.house.is_some() => shown,
            None => format!("Branches collapsed · {shown}"),
        };
        if let Some(h) = &self.view.house {
            text = format!("House: {h} · {text}");
        }
        let galley = ui
            .painter()
            .layout_no_wrap(text, FontId::proportional(13.0), pal.text);
        let (pad, button_w, h) = (8.0, 72.0, 28.0);
        let width = (galley.size().x + 3.0 * pad + button_w).min(canvas.width() - 24.0);
        let rect = Rect::from_min_size(canvas.min + vec2(12.0, 12.0), vec2(width, h));
        let painter = ui.painter_at(canvas);
        painter.rect(
            rect,
            CornerRadius::same(6),
            pal.ribbon_body,
            Stroke::new(1.0, pal.card_border),
            StrokeKind::Inside,
        );
        let text_clip = Rect::from_min_max(
            rect.min,
            pos2(rect.right() - 2.0 * pad - button_w, rect.bottom()),
        );
        painter.with_clip_rect(text_clip.intersect(canvas)).galley(
            pos2(rect.left() + pad, rect.center().y - galley.size().y / 2.0),
            galley,
            pal.text,
        );
        let button = Rect::from_min_size(
            pos2(rect.right() - pad - button_w, rect.top() + 3.0),
            vec2(button_w, h - 6.0),
        );
        if ui
            .put(button, egui::Button::new("Show All"))
            .on_hover_text("Show the whole tree with every branch expanded")
            .clicked()
        {
            self.show_all();
        }
        #[cfg(test)]
        {
            self.canvas_layout.show_all = Some(button);
        }
    }

    /// The overview map in the canvas corner: every visible card, the
    /// relationship path and selection, and the part the canvas shows.
    /// Clicking glides the view there; dragging moves it along.
    fn minimap(&mut self, ui: &mut egui::Ui, canvas: Rect, highlight: Option<&PathHighlight>) {
        if !self.show_minimap || self.layout.nodes.is_empty() {
            return;
        }
        let Some(map) = minimap_rect(canvas) else {
            return;
        };
        let xf = MinimapTransform::new(map, self.layout.bounds);
        let resp = ui
            .interact(
                map,
                egui::Id::unique("canvas_minimap"),
                Sense::click_and_drag(),
            )
            .on_hover_text("Click or drag to move the view");
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, "Tree minimap"));
        if let Some(p) = resp.interact_pointer_pos() {
            let world = xf.to_world(p);
            if resp.dragged() || resp.drag_started() {
                self.camera.center = world;
                self.pan_target = None;
            } else if resp.clicked() {
                self.pan_target = Some(world);
            }
        }
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }

        let pal = self.palette();
        let painter = ui.painter_at(map);
        painter.rect(
            map,
            CornerRadius::same(6),
            pal.ribbon_body,
            Stroke::new(1.0, pal.card_border),
            StrokeKind::Inside,
        );
        for (&id, node) in &self.layout.nodes {
            let mut r = xf.rect_to_map(node.rect);
            r = Rect::from_center_size(r.center(), r.size().max(vec2(2.0, 1.5)));
            let color = if self.selected == Some(id) {
                pal.selection_stroke
            } else if highlight.is_some_and(|h| h.people.contains(&id)) {
                pal.path_highlight
            } else {
                pal.connector
            };
            painter.rect_filled(r, CornerRadius::ZERO, color);
        }
        let cam = self.camera;
        let seen = Rect::from_min_max(
            xf.to_map(cam.to_world(canvas, canvas.min)),
            xf.to_map(cam.to_world(canvas, canvas.max)),
        );
        let seen = seen.intersect(map.shrink(1.0));
        if seen.is_positive() {
            painter.rect(
                seen,
                CornerRadius::same(2),
                pal.ribbon_accent.gamma_multiply(0.12),
                Stroke::new(1.5, pal.ribbon_accent),
                StrokeKind::Inside,
            );
        }
        #[cfg(test)]
        {
            self.canvas_layout.minimap = Some(map);
            self.canvas_layout.minimap_view = Some(seen);
        }
    }

    /// Keys that act on the canvas while it has keyboard focus.
    fn canvas_keys(&mut self, ui: &egui::Ui, canvas: Rect) {
        let (navs, delete, zoom_in, zoom_out, fit) = ui.input(|i| {
            let plain = !i.modifiers.command && !i.modifiers.alt;
            let pressed = |k| plain && i.key_pressed(k);
            let mut navs = Vec::new();
            if pressed(Key::Tab) {
                navs.push(if i.modifiers.shift {
                    Nav::Prev
                } else {
                    Nav::Next
                });
            }
            for (k, n) in [
                (Key::ArrowLeft, Nav::Left),
                (Key::ArrowRight, Nav::Right),
                (Key::ArrowUp, Nav::Up),
                (Key::ArrowDown, Nav::Down),
            ] {
                if pressed(k) {
                    navs.push(n);
                }
            }
            (
                navs,
                pressed(Key::Delete) || pressed(Key::Backspace),
                pressed(Key::Plus) || pressed(Key::Equals),
                pressed(Key::Minus),
                pressed(Key::Num0),
            )
        });
        for n in navs {
            self.navigate(n);
        }
        if delete {
            if let Some(id) = self.selected.filter(|id| self.doc.contains(*id)) {
                self.confirm_delete = Some(id);
            }
        }
        if zoom_in {
            self.camera.zoom_at(canvas, canvas.center(), KEY_ZOOM_STEP);
        }
        if zoom_out {
            self.camera
                .zoom_at(canvas, canvas.center(), 1.0 / KEY_ZOOM_STEP);
        }
        if fit {
            self.fit_requested = true;
        }
    }

    fn warnings_panel(&mut self, ctx: &egui::Context) {
        if !self.show_warnings || !self.has_warnings() {
            self.show_warnings = false;
            return;
        }
        let text = warnings_text(&self.import_warnings, &self.export_notes);
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("warnings_panel")).show(ctx, |ui| {
            ui.set_width(ctx.content_rect().width().min(640.0) - 48.0);
            ui.heading(if self.import_warnings.is_empty() {
                "Export notes"
            } else {
                "Import warnings"
            });
            ui.label(
                "Parts of the file Lineage skipped or changed. Everything else was kept. \
                 Select text to copy it, or copy the whole list.",
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 220.0).max(120.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut text.as_str())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    );
                });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Copy all").clicked() {
                    ui.ctx().copy_text(text.clone());
                    self.status = "Copied warnings".into();
                }
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
        if close || modal.should_close() {
            self.show_warnings = false;
        }
    }

    /// The non-modal "Find Duplicates" window: candidate pairs with their
    /// match reasons, buttons to jump to either person and to dismiss a
    /// pair for this session. Candidates are drawn straight from the scan
    /// result (at most [`DEFAULT_CANDIDATE_LIMIT`]) without copying them.
    fn duplicates_panel(&mut self, ctx: &egui::Context) {
        if self.poll_duplicate_scan() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        let Some(panel) = self.duplicates.take() else {
            return;
        };
        let scanning = self.duplicate_worker.is_some();
        let dismissed_session = self.dismissed_duplicates.len();
        let stale = panel
            .result
            .as_ref()
            .is_some_and(|(rev, _)| *rev != self.revision);
        let (visible, _, deleted) = self.count_duplicates(panel.candidates());
        let pal = self.palette();
        let mut open = true;
        let mut action = None;
        egui::Window::new("Find Duplicates")
            .id(egui::Id::unique("find_duplicates"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .default_height(420.0)
            .show(ctx, |ui| {
                ui.label(
                    "People who may have been entered twice. Lineage never changes them \
                     on its own: jump to each person to compare, or choose Merge… to \
                     reconcile a pair field by field.",
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!scanning, egui::Button::new("Refresh"))
                        .on_hover_text("Scan the tree again")
                        .clicked()
                    {
                        action = Some(DuplicateAction::Refresh);
                    }
                    if scanning {
                        ui.spinner();
                        ui.weak("Scanning…");
                    } else if stale {
                        ui.colored_label(pal.warning, "Tree changed since this scan");
                    }
                });
                if let Some(error) = &panel.error {
                    ui.colored_label(pal.danger, error);
                }
                ui.separator();
                let Some((_, scan)) = &panel.result else {
                    return; // The first scan is still running.
                };
                if visible == 0 {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.heading("No duplicates found");
                        ui.label(if scan.truncated() {
                            "More possible pairs remain beyond the listed ones: \
                             press Refresh to list them."
                        } else if dismissed_session > 0 {
                            "Every remaining possible pair has been dismissed."
                        } else {
                            "No two people look like the same person."
                        });
                        ui.add_space(12.0);
                    });
                } else if scan.truncated() {
                    ui.label(format!(
                        "Showing the {} most likely of {} possible duplicate pairs",
                        scan.candidates.len(),
                        scan.total
                    ));
                } else {
                    ui.label(format!("{visible} possible duplicate pair(s)"));
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height((ctx.content_rect().height() - 260.0).max(120.0))
                    .show(ui, |ui| {
                        for c in scan
                            .candidates
                            .iter()
                            .filter(|c| self.duplicate_status(c) == PairStatus::Visible)
                        {
                            if let Some(a) = self.duplicate_row(ui, pal, c) {
                                action = Some(a);
                            }
                        }
                    });
                if dismissed_session > 0 || deleted > 0 {
                    ui.separator();
                }
                if dismissed_session > 0 {
                    ui.horizontal(|ui| {
                        ui.weak(format!(
                            "{dismissed_session} pair(s) dismissed this session"
                        ));
                        if ui.small_button("Show again").clicked() {
                            action = Some(DuplicateAction::Restore);
                        }
                    });
                }
                if deleted > 0 {
                    ui.weak(format!(
                        "{deleted} pair(s) no longer apply because a person was deleted"
                    ));
                }
            });
        self.duplicates = Some(panel);
        if !open {
            self.close_duplicates_panel();
            return;
        }
        match action {
            Some(DuplicateAction::Jump(id)) => self.jump_to(id),
            Some(DuplicateAction::Merge(a, b)) => self.open_merge(a, b),
            Some(DuplicateAction::Dismiss(pair)) => self.dismiss_duplicate(pair),
            Some(DuplicateAction::Refresh) => self.request_duplicate_scan(),
            Some(DuplicateAction::Restore) => self.restore_dismissed_duplicates(),
            None => {}
        }
    }

    /// One candidate pair of the "Find Duplicates" window.
    fn duplicate_row(
        &self,
        ui: &mut egui::Ui,
        pal: &Palette,
        c: &DuplicateCandidate,
    ) -> Option<DuplicateAction> {
        let mut action = None;
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            let color = match c.confidence {
                Confidence::High => pal.danger,
                Confidence::Medium => pal.warning,
            };
            ui.horizontal(|ui| {
                ui.colored_label(color, format!("{} confidence", c.confidence.label()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Dismiss")
                        .on_hover_text("Hide this pair until the tree is replaced")
                        .clicked()
                    {
                        action = Some(DuplicateAction::Dismiss(c.pair()));
                    }
                    if ui
                        .small_button("Merge…")
                        .on_hover_text("Compare the two people and merge them into one")
                        .clicked()
                    {
                        action = Some(DuplicateAction::Merge(c.a, c.b));
                    }
                });
            });
            for (tag, id) in [("A", c.a), ("B", c.b)] {
                ui.horizontal(|ui| {
                    if ui
                        .small_button(format!("Jump to {tag}"))
                        .on_hover_text("Select and show this person")
                        .clicked()
                    {
                        action = Some(DuplicateAction::Jump(id));
                    }
                    if let Some(p) = self.doc.person(id) {
                        ui.label(duplicate_person_label(p));
                    }
                });
            }
            for reason in &c.reasons {
                ui.weak(format!("• {reason}"));
            }
        });
        action
    }

    /// The modal "Merge People" dialog: Person A (kept) and Person B
    /// (absorbed) side by side with a choice per field, the relationships
    /// after the merge, and any conflict that blocks it (Merge disabled).
    fn merge_dialog(&mut self, ctx: &egui::Context) {
        let Some(preview) = self.merge_preview() else {
            return;
        };
        let plan = self.merge.as_ref().expect("open").plan.clone();
        let (Some(kp), Some(ap)) = (self.doc.person(plan.keep), self.doc.person(plan.absorb))
        else {
            self.merge = None;
            return;
        };
        let pal = self.palette();
        let show_dynasty = self.modules.has(dynasty::INSPECTOR);
        let label = |id: PersonId| {
            self.doc
                .person(id)
                .map_or_else(|| id.to_string(), duplicate_person_label)
        };
        enum Act {
            Field(MergeField, MergeFieldChoice),
            Notes(NotesChoice),
            Swap,
            Merge,
            Cancel,
        }
        let mut act = None;
        let modal = egui::Modal::new(egui::Id::unique("merge_people")).show(ctx, |ui| {
            ui.set_width(ctx.content_rect().width().min(760.0) - 48.0);
            ui.heading("Merge People");
            ui.label(
                "Choose where each fact comes from. Person A keeps their id; Person B \
                 is removed and their parents, children and partners move to A. \
                 Undo reverses the whole merge.",
            );
            ui.horizontal(|ui| {
                ui.strong(format!("A (keep): {}", label(plan.keep)));
                if ui
                    .small_button("⇄ Swap")
                    .on_hover_text("Keep B's id instead; the chosen facts stay")
                    .clicked()
                {
                    act = Some(Act::Swap);
                }
            });
            ui.strong(format!("B (absorb): {}", label(plan.absorb)));
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 260.0).max(160.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new("merge_fields")
                        .num_columns(3)
                        .striped(true)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.strong("Field");
                            ui.strong("Person A");
                            ui.strong("Person B");
                            ui.end_row();
                            for field in MergeField::ALL {
                                if field.is_dynasty()
                                    && !show_dynasty
                                    && field.is_blank(&kp.data)
                                    && field.is_blank(&ap.data)
                                {
                                    continue;
                                }
                                ui.label(field.label());
                                let chosen = plan.choices.get(field);
                                for (side, data) in [
                                    (MergeFieldChoice::Keep, &kp.data),
                                    (MergeFieldChoice::Absorb, &ap.data),
                                ] {
                                    let text = field.display_value(data);
                                    let text = if text.trim().is_empty() {
                                        "—".to_owned()
                                    } else {
                                        one_line(&text, 40)
                                    };
                                    if ui.radio(chosen == side, text).clicked() && chosen != side {
                                        act = Some(Act::Field(field, side));
                                    }
                                }
                                ui.end_row();
                            }
                            ui.label("Notes");
                            for notes in [&kp.data.notes, &ap.data.notes] {
                                if notes.trim().is_empty() {
                                    ui.weak("—");
                                } else {
                                    ui.label(one_line(notes, 40)).on_hover_text(notes.as_str());
                                }
                            }
                            ui.end_row();
                        });
                    ui.horizontal(|ui| {
                        ui.label("Notes:");
                        for (choice, text) in [
                            (NotesChoice::Keep, "Keep A"),
                            (NotesChoice::Absorb, "Keep B"),
                            (NotesChoice::Combine, "Combine A + B"),
                        ] {
                            let on = plan.choices.notes == choice;
                            if ui.radio(on, text).clicked() && !on {
                                act = Some(Act::Notes(choice));
                            }
                        }
                    });
                    ui.separator();
                    ui.strong("Relationships after the merge");
                    match &preview {
                        Err(e) => {
                            ui.colored_label(pal.danger, e.to_string());
                        }
                        Ok(p) => {
                            let names = |ids: &[PersonId], moved: &[PersonId]| -> String {
                                if ids.is_empty() {
                                    return "none".to_owned();
                                }
                                ids.iter()
                                    .map(|id| {
                                        let name = self.name_of(*id);
                                        if moved.contains(id) {
                                            format!("{name} (from B)")
                                        } else {
                                            name
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            };
                            ui.label(format!(
                                "Parents: {}",
                                names(&p.parents, &p.transferred_parents)
                            ));
                            ui.label(format!(
                                "Children: {}",
                                names(&p.children, &p.transferred_children)
                            ));
                            ui.label(format!(
                                "Partners: {}",
                                names(&p.partners, &p.transferred_partners)
                            ));
                            if p.deduplicated_links > 0 {
                                ui.weak(format!(
                                    "{} link(s) both people shared will be combined",
                                    p.deduplicated_links
                                ));
                            }
                            for m in &p.marriages {
                                let detail = [m.result.date.trim(), m.result.place.trim()]
                                    .into_iter()
                                    .filter(|s| !s.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                let text = format!(
                                    "Marriage with {}: {}",
                                    self.name_of(m.partner),
                                    if detail.is_empty() {
                                        "no details"
                                    } else {
                                        &detail
                                    }
                                );
                                if m.has_conflict() {
                                    ui.colored_label(
                                        pal.warning,
                                        format!("{text} (A's details win where both differ)"),
                                    );
                                } else {
                                    ui.weak(text);
                                }
                            }
                            if p.dropped_link_fields > 0 {
                                ui.colored_label(
                                    pal.warning,
                                    format!(
                                        "{} unknown field(s) of B's partner links will be \
                                         dropped: A's link already has its own",
                                        p.dropped_link_fields
                                    ),
                                );
                            }
                            for c in &p.conflicts {
                                ui.colored_label(pal.danger, format!("Blocked: {c}"));
                            }
                        }
                    }
                });
            ui.separator();
            let can_merge = preview.as_ref().is_ok_and(|p| !p.is_blocked());
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(can_merge, egui::Button::new("Merge"))
                    .on_disabled_hover_text("Resolve the conflicts above first")
                    .clicked()
                {
                    act = Some(Act::Merge);
                }
                if ui.button("Cancel").clicked() {
                    act = Some(Act::Cancel);
                }
            });
        });
        if act.is_none() && modal.should_close() {
            act = Some(Act::Cancel);
        }
        match act {
            Some(Act::Field(field, choice)) => self.set_merge_choice(field, choice),
            Some(Act::Notes(choice)) => self.set_merge_notes(choice),
            Some(Act::Swap) => self.swap_merge(),
            Some(Act::Merge) => {
                self.execute_merge();
            }
            Some(Act::Cancel) => self.merge = None,
            None => {}
        }
    }

    /// The non-modal "Find Relationship" window: two person pickers, the
    /// relationship label(s), and the active path's common ancestors and
    /// steps. The active path is highlighted on the canvas.
    fn relationship_panel(&mut self, ctx: &egui::Context) {
        self.refresh_relationship();
        let Some(mut panel) = self.relationship.take() else {
            return;
        };
        let pal = self.palette();
        let mut open = true;
        let mut action = None;
        egui::Window::new("Find Relationship")
            .id(egui::Id::unique("find_relationship"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(420.0)
            .default_height(480.0)
            .show(ctx, |ui| {
                ui.label(
                    "Choose two people to see how they are related. The path is \
                     highlighted on the tree.",
                );
                ui.add_space(4.0);
                self.relationship_picker(
                    ui,
                    RelationshipSlot::A,
                    panel.a,
                    &mut panel.query_a,
                    &mut action,
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            panel.a.is_some() || panel.b.is_some(),
                            egui::Button::new("Swap"),
                        )
                        .on_hover_text("Swap person A and person B")
                        .clicked()
                    {
                        action = Some(RelationshipAction::Swap);
                    }
                    if ui
                        .add_enabled(
                            panel.a.is_some() || panel.b.is_some(),
                            egui::Button::new("Clear"),
                        )
                        .on_hover_text("Forget both people")
                        .clicked()
                    {
                        action = Some(RelationshipAction::Clear);
                    }
                });
                self.relationship_picker(
                    ui,
                    RelationshipSlot::B,
                    panel.b,
                    &mut panel.query_b,
                    &mut action,
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .max_height((ctx.content_rect().height() - 320.0).max(120.0))
                    .show(ui, |ui| {
                        if let Some(a) = self.relationship_result(ui, pal, &panel) {
                            action = Some(a);
                        }
                    });
            });
        self.relationship = Some(panel);
        if !open {
            self.close_relationship_finder();
            return;
        }
        if let Some(action) = action {
            self.apply_relationship_action(action);
        }
    }

    /// One person picker: the chosen person, "Use Selected", and a filter
    /// listing matching people to choose from.
    fn relationship_picker(
        &self,
        ui: &mut egui::Ui,
        slot: RelationshipSlot,
        current: Option<PersonId>,
        query: &mut String,
        action: &mut Option<RelationshipAction>,
    ) {
        ui.horizontal(|ui| {
            ui.strong(slot.title());
            match current.and_then(|id| self.doc.person(id)) {
                Some(p) => {
                    ui.label(duplicate_person_label(p));
                }
                None => {
                    ui.weak("(not chosen)");
                }
            }
        });
        ui.horizontal(|ui| {
            let selected = self.selected.filter(|id| self.doc.contains(*id));
            if ui
                .add_enabled(selected.is_some(), egui::Button::new("Use Selected"))
                .on_hover_text("Use the person selected on the tree")
                .clicked()
            {
                if let Some(id) = selected {
                    *action = Some(RelationshipAction::Set(slot, id));
                }
            }
            ui.add(
                egui::TextEdit::singleline(query)
                    .id(egui::Id::unique(("relationship_filter", slot)))
                    .hint_text("Filter people…")
                    .desired_width(ui.available_width()),
            );
        });
        if query.trim().is_empty() {
            return;
        }
        let (hits, total) = self.relationship_matches(query);
        if hits.is_empty() {
            ui.weak("No matches");
            return;
        }
        ui.indent(("relationship_hits", slot), |ui| {
            for id in hits {
                let Some(p) = self.doc.person(id) else {
                    continue;
                };
                if ui
                    .selectable_label(current == Some(id), duplicate_person_label(p))
                    .clicked()
                {
                    *action = Some(RelationshipAction::Set(slot, id));
                }
            }
            if total > PICKER_LIMIT {
                ui.weak(format!(
                    "{} more match(es): refine the filter",
                    total - PICKER_LIMIT
                ));
            }
        });
    }

    /// The relationship label(s) and the active path's details.
    fn relationship_result(
        &self,
        ui: &mut egui::Ui,
        pal: &Palette,
        panel: &RelationshipPanel,
    ) -> Option<RelationshipAction> {
        let mut action = None;
        let Some((_, result)) = &panel.result else {
            ui.weak("Choose person A and person B.");
            return None;
        };
        let summary = match result {
            Ok(s) => s,
            Err(TreeError::SelfLink) => {
                ui.colored_label(pal.warning, "Person A and person B are the same person.");
                return None;
            }
            Err(e) => {
                ui.colored_label(pal.danger, e.to_string());
                return None;
            }
        };
        let name = |id: PersonId| {
            self.doc
                .person(id)
                .map_or_else(|| id.to_string(), |p| p.display_name().to_owned())
        };
        if !summary.is_related() {
            ui.heading(summary.headline());
            ui.label("No parent, child or partner links connect these two people.");
            return None;
        }
        ui.label(format!("{} is {}'s", name(summary.b), name(summary.a)));
        ui.heading(summary.headline());
        if summary.paths.len() > 1 {
            ui.add_space(4.0);
            ui.strong(format!("{} paths, shortest first", summary.paths.len()));
            for (i, path) in summary.paths.iter().enumerate() {
                let text = format!(
                    "{}. {} ({} link{})",
                    i + 1,
                    path.label,
                    path.steps.len(),
                    if path.steps.len() == 1 { "" } else { "s" }
                );
                if ui.selectable_label(panel.active == i, text).clicked() {
                    action = Some(RelationshipAction::Choose(i));
                }
            }
        }
        if summary.truncated {
            ui.weak(format!(
                "More paths exist; only the shortest {MAX_RELATIONSHIP_PATHS} are listed."
            ));
        }
        let Some(path) = summary.paths.get(panel.active) else {
            return action;
        };
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(&path.label);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Fit Path")
                    .on_hover_text("Frame the highlighted people on the tree")
                    .clicked()
                {
                    action = Some(RelationshipAction::FitPath);
                }
            });
        });
        if !path.common_ancestors.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(if path.common_ancestors.len() == 1 {
                    "Common ancestor:"
                } else {
                    "Common ancestors:"
                });
                for &id in &path.common_ancestors {
                    if ui.link(name(id)).on_hover_text("Select and show").clicked() {
                        action = Some(RelationshipAction::Jump(id));
                    }
                }
            });
        }
        ui.label("Path:");
        ui.horizontal_wrapped(|ui| {
            ui.weak("Start at");
            if ui.link(name(summary.a)).clicked() {
                action = Some(RelationshipAction::Jump(summary.a));
            }
            ui.weak("(A)");
        });
        for (i, step) in path.steps.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                ui.weak(format!("{}.", i + 1));
                if ui
                    .link(name(step.to))
                    .on_hover_text("Select and show")
                    .clicked()
                {
                    action = Some(RelationshipAction::Jump(step.to));
                }
                ui.label(format!(
                    "is the {} of {}",
                    step.kind.noun(),
                    name(step.from)
                ));
            });
        }
        action
    }

    /// Whether a modal dialog is showing (global and canvas keys pause).
    fn modal_open(&self) -> bool {
        self.confirm_delete.is_some()
            || self.confirm_discard.is_some()
            || self.confirm_recover.is_some()
            || self.error.is_some()
            || self.add_choice.is_some()
            || self.show_warnings
            || self.show_about
            || self.show_modules
            || self.show_packs
            || self.privacy_export.is_some()
            || self.merge.is_some()
    }

    fn has_warnings(&self) -> bool {
        !self.import_warnings.is_empty() || !self.export_notes.is_empty()
    }

    fn add_choice_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut choice) = self.add_choice.clone() else {
            return;
        };
        let mut decision = None;
        let modal = egui::Modal::new(egui::Id::unique("add_choice")).show(ctx, |ui| {
            match &mut choice {
                AddChoice::Child {
                    parent,
                    options,
                    co_parent,
                    link_partners,
                } => {
                    ui.heading("Add child");
                    ui.label(format!(
                        "Other parent of the new child of “{}”:",
                        self.name_of(*parent)
                    ));
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for &o in options.iter() {
                                let tag = if self.doc.are_partners(*parent, o) {
                                    "partner"
                                } else {
                                    "co-parent"
                                };
                                ui.radio_value(
                                    co_parent,
                                    Some(o),
                                    format!("{} {} ({tag})", o, self.name_of(o)),
                                );
                            }
                            ui.radio_value(co_parent, None, "None (single parent)");
                        });
                    if let Some(cp) = *co_parent {
                        if !self.doc.are_partners(*parent, cp) {
                            ui.checkbox(link_partners, "Also link the parents as partners");
                        }
                    }
                }
                AddChoice::Parent {
                    child,
                    existing,
                    link_partners,
                } => {
                    ui.heading("Add second parent");
                    ui.label(format!(
                        "“{}” already has one parent, “{}”.",
                        self.name_of(*child),
                        self.name_of(*existing)
                    ));
                    ui.checkbox(
                        link_partners,
                        format!(
                            "Also link the new parent as a partner of “{}”",
                            self.name_of(*existing)
                        ),
                    );
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Add").clicked() {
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
        match decision {
            Some(true) => {
                self.add_choice = None;
                self.finish_add(choice);
            }
            Some(false) => self.add_choice = None,
            None => self.add_choice = Some(choice),
        }
    }

    fn about_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_about {
            return;
        }
        let icon = self
            .about_icon
            .get_or_insert_with(|| {
                let data = crate::icon::icon_data();
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [data.width as usize, data.height as usize],
                    &data.rgba,
                );
                ctx.load_texture("lineage-icon", image, egui::TextureOptions::LINEAR)
            })
            .clone();
        let modal = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new(&icon).fit_to_exact_size(vec2(96.0, 96.0)));
                ui.heading("Lineage");
                ui.label(format!("Version {}", lineage_core::APP_VERSION));
                ui.label("A local-first desktop genealogy application.");
                ui.weak("© Prtal Technologies");
                ui.add_space(6.0);
                ui.button("OK").clicked()
            })
            .inner
        });
        if modal.inner || modal.should_close() {
            self.show_about = false;
        }
    }

    /// The Export Private Copy… dialog: what happens to living people, the
    /// format, a per-person override for each one, a live count of what the
    /// copy will contain, and then the save.
    fn privacy_export_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.privacy_export.take() else {
            return;
        };
        dialog.refresh(&self.doc);
        let before = (dialog.mode, dialog.choice);
        let mut toggles: Vec<(PersonId, bool, bool)> = Vec::new();
        let mut export_clicked = false;
        let mut cancel_clicked = false;
        let modal = egui::Modal::new(egui::Id::unique("privacy_export")).show(ctx, |ui| {
            ui.set_max_width(580.0);
            ui.heading("Export Private Copy");
            ui.label(DISCLOSURE);
            ui.add_space(6.0);
            ui.strong("Living people");
            for mode in OFFERED_MODES {
                ui.radio_value(&mut dialog.mode, mode, mode.label());
                ui.indent(mode.label(), |ui| ui.weak(mode_hint(mode)));
            }
            ui.add_space(4.0);
            ui.strong("Format");
            ui.horizontal_wrapped(|ui| {
                for choice in ExportChoice::ALL {
                    ui.radio_value(&mut dialog.choice, choice, choice.label());
                }
            });
            ui.separator();
            if let Some(snap) = &dialog.snapshot {
                ui.label(tree_summary(&snap.report));
                ui.strong(copy_summary(&snap.report));
            }
            ui.separator();
            ui.strong("Each person (tick to hide them; the dates decide unless you change it)");
            if let Some(snap) = &dialog.snapshot {
                let row_h = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, snap.people.len(), |ui, range| {
                        for entry in &snap.people[range] {
                            let mut hidden = entry.effective.is_living();
                            let note = if entry.overridden.is_some() {
                                " · set by you"
                            } else {
                                ""
                            };
                            let text =
                                format!("{} — {}{note}", entry.name, entry.effective.label());
                            if ui.checkbox(&mut hidden, text).changed() {
                                toggles.push((entry.id, entry.automatic.is_living(), hidden));
                            }
                        }
                    });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Export…").clicked() {
                    export_clicked = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel_clicked = true;
                }
            });
        });
        let changed = !toggles.is_empty() || (dialog.mode, dialog.choice) != before;
        for (id, automatic, hidden) in toggles {
            dialog.set_hidden(id, automatic, hidden);
        }
        if cancel_clicked || modal.should_close() {
            return;
        }
        // The counts shown above were drawn before this frame's change:
        // recount now, and ask for another frame so they show it.
        dialog.refresh(&self.doc);
        if changed {
            ctx.request_repaint();
        }
        // A successful save closes the dialog; a failed one keeps it open so
        // the error can be read and the choice changed.
        if export_clicked && self.privacy_export_save(&dialog) {
            return;
        }
        self.privacy_export = Some(dialog);
    }

    /// Asks where to write the private copy, then writes it. Returns true
    /// when a file was written.
    fn privacy_export_save(&mut self, dialog: &PrivacyExportDialog) -> bool {
        let ext = dialog.choice.extension();
        let mut picker = rfd::FileDialog::new()
            .set_title("Export Private Copy")
            .set_file_name(dialog.default_file_name())
            .add_filter(dialog.choice.label(), &[ext]);
        if let Some(dir) = self.current_dir() {
            picker = picker.set_directory(dir);
        }
        let Some(picked) = picker.save_file() else {
            return false;
        };
        let path = with_choice_extension(&picked, dialog.choice);
        self.privacy_export_to(dialog, &path)
    }

    /// Writes the private copy of the tree to `path`. Only the copy is
    /// serialised, so the open tree, its file and its saved state are
    /// untouched. Refuses to overwrite the open `.lineage` file or the
    /// GEDCOM the tree was imported from.
    fn privacy_export_to(&mut self, dialog: &PrivacyExportDialog, path: &Path) -> bool {
        let fail = |app: &mut Self, why: &str| {
            app.status = format!("Export failed: {}", display_file(path));
            app.error = Some(format!("Could not export {}:\n{why}", path.display()));
            false
        };
        if self.path.as_deref().is_some_and(|cur| same_file(path, cur)) {
            return fail(
                self,
                "that is the open tree's .lineage file. Choose a different file name for the copy.",
            );
        }
        if self
            .import_source
            .as_deref()
            .is_some_and(|src| same_file(path, src))
        {
            return fail(
                self,
                "that is the GEDCOM file this tree was imported from. Choose a different file \
                 name for the copy.",
            );
        }
        let export = match dialog.export(&self.doc, self.card_features()) {
            Ok(export) => export,
            Err(e) => return fail(self, &e.to_string()),
        };
        if let Err(e) = lineage_core::write_atomic(path, &export.bytes) {
            return fail(self, &e.to_string());
        }
        self.status = format!(
            "Exported private copy {} ({}; {})",
            display_file(path),
            dialog.choice.label(),
            mode_effect(&export.report)
        );
        if !export.notes.is_empty() {
            self.status.push_str(&format!(
                "; {} value(s) only round-trip exactly in Lineage",
                export.notes.len()
            ));
        }
        self.export_notes = export.notes;
        true
    }

    /// The Modules… dialog: every optional module with its version,
    /// description, dependencies and an on / off switch.
    fn modules_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_modules {
            return;
        }
        let mut toggles: Vec<(&'static str, bool)> = Vec::new();
        #[cfg(test)]
        self.modules_layout.toggles.clear();
        let modal = egui::Modal::new(egui::Id::unique("modules")).show(ctx, |ui| {
            ui.set_max_width(440.0);
            ui.heading("Modules");
            ui.label(
                "Optional features. Turning a module off only hides its tools and \
                 visuals: the information it shows stays in your trees.",
            );
            ui.add_space(6.0);
            for d in self.module_registry.descriptors() {
                ui.separator();
                let mut on = self.modules.is_enabled(d.id);
                let r = ui.checkbox(&mut on, egui::RichText::new(d.name).strong());
                #[cfg(test)]
                self.modules_layout.toggles.push((d.id, r.rect));
                if r.changed() {
                    toggles.push((d.id, on));
                }
                ui.weak(format!("Version {} · {}", d.version, d.id));
                ui.label(d.description);
                let deps = if d.dependencies.is_empty() {
                    "none".to_owned()
                } else {
                    d.dependencies
                        .iter()
                        .map(|id| self.module_registry.get(id).map_or(*id, |m| m.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                ui.weak(format!("Requires: {deps}"));
                let dependents = self.module_registry.dependents(d.id);
                if !dependents.is_empty() {
                    ui.weak(format!("Required by: {}", dependents.join(", ")));
                }
            }
            if !self.unknown_modules.is_empty() {
                ui.separator();
                ui.weak(format!(
                    "Not available in this version (kept for later): {}",
                    self.unknown_modules.join(", ")
                ));
            }
            ui.add_space(6.0);
            ui.button("Done").clicked()
        });
        for (id, on) in toggles {
            self.set_module_enabled(id, on);
        }
        if modal.inner || modal.should_close() {
            self.show_modules = false;
        }
    }

    /// The Data Packs… dialog: the storage folder, every installed pack
    /// with its category, version, license / attribution and integrity /
    /// compatibility status, an on / off switch and Remove, and Install
    /// from Folder…. Everything is local; nothing is downloaded.
    fn packs_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_packs {
            return;
        }
        enum Act {
            Toggle(String, bool),
            AskRemove(String),
            Remove(String),
            CancelRemove,
            Install,
            ChooseDir,
            DefaultDir,
            Refresh,
        }
        let mut acts: Vec<Act> = Vec::new();
        #[cfg(test)]
        {
            self.packs_layout = PacksLayout::default();
        }
        // Place counts and load problems of enabled gazetteer packs.
        let gazetteer = (!self
            .packs
            .active_in(lineage_core::PackCategory::Gazetteer)
            .is_empty())
        .then(|| self.place_gazetteer());
        // Leave room for the modal's frame at the minimum window size.
        let screen = ctx.content_rect();
        let max_height = (screen.height() - 150.0).max(120.0);
        let width = (screen.width() - 64.0).clamp(240.0, 520.0);
        let modal = egui::Modal::new(egui::Id::unique("data_packs")).show(ctx, |ui| {
            ui.set_width(width);
            ui.heading("Data Packs");
            ui.label(
                "Reference data — place lists, calendars, themes, heraldry, name \
                 dictionaries, translations — installed from folders on this computer. \
                 Packs contain data only, never programs, and are checked before use. \
                 Lineage never downloads packs on its own.",
            );
            ui.add_space(4.0);
            let scroll = egui::ScrollArea::vertical()
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Folder:");
                        match self.pack_dir() {
                            Some(d) => ui.monospace(d.display().to_string()),
                            None => ui.weak("none chosen"),
                        };
                    });
                    ui.horizontal_wrapped(|ui| {
                        let r = ui.button("Install from Folder…");
                        #[cfg(test)]
                        {
                            self.packs_layout.install = Some(r.rect);
                        }
                        if r.clicked() {
                            acts.push(Act::Install);
                        }
                        let r = ui.button("Change Folder…");
                        #[cfg(test)]
                        {
                            self.packs_layout.choose_dir = Some(r.rect);
                        }
                        if r.clicked() {
                            acts.push(Act::ChooseDir);
                        }
                        if self.custom_pack_dir.is_some()
                            && self.default_pack_dir.is_some()
                            && ui.button("Use Default Folder").clicked()
                        {
                            acts.push(Act::DefaultDir);
                        }
                        if ui.button("Refresh").clicked() {
                            acts.push(Act::Refresh);
                        }
                    });
                    if let Some(msg) = &self.pack_message {
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new(msg).italics());
                    }
                    let installed: Vec<_> = self.packs.packs().cloned().collect();
                    if installed.is_empty() {
                        ui.separator();
                        ui.weak("No data packs installed.");
                    }
                    for p in &installed {
                        ui.separator();
                        let usable = p.status.is_usable();
                        let mut on = self.packs.is_requested(&p.id);
                        let title = p.manifest.as_ref().map_or(p.id.clone(), |m| m.name.clone());
                        let r = ui.add_enabled(
                            usable || on,
                            egui::Checkbox::new(&mut on, egui::RichText::new(title).strong()),
                        );
                        #[cfg(test)]
                        self.packs_layout.toggles.push((p.id.clone(), r.rect));
                        if r.changed() {
                            acts.push(Act::Toggle(p.id.clone(), on));
                        }
                        if let Some(m) = &p.manifest {
                            ui.weak(format!(
                                "{} · version {} · {}",
                                m.category.label(),
                                m.version,
                                m.id
                            ));
                            ui.label(format!("By {} · License: {}", m.author, m.license));
                            if let Some(a) = &m.attribution {
                                ui.weak(format!("Attribution: {a}"));
                            }
                            if !m.description.is_empty() {
                                ui.label(&m.description);
                            }
                            if !m.dependencies.is_empty() {
                                let deps: Vec<String> = m
                                    .dependencies
                                    .iter()
                                    .map(|d| match &d.min_version {
                                        Some(v) => format!("{} ≥ {v}", d.id),
                                        None => d.id.clone(),
                                    })
                                    .collect();
                                ui.weak(format!("Requires: {}", deps.join(", ")));
                            }
                            if !m.conflicts.is_empty() {
                                ui.weak(format!("Conflicts with: {}", m.conflicts.join(", ")));
                            }
                        }
                        let (text, ok) = pack_status_line(&self.packs, p);
                        #[cfg(test)]
                        self.packs_layout
                            .statuses
                            .push((p.id.clone(), text.clone()));
                        let color = if ok {
                            ui.visuals().text_color()
                        } else {
                            ui.visuals().warn_fg_color
                        };
                        ui.colored_label(color, text);
                        if let Some((text, ok)) = gazetteer
                            .as_deref()
                            .filter(|_| self.packs.is_active(&p.id))
                            .and_then(|g| gazetteer_status_line(g, &p.id))
                        {
                            #[cfg(test)]
                            self.packs_layout
                                .gazetteer
                                .push((p.id.clone(), text.clone()));
                            if ok {
                                ui.weak(text);
                            } else {
                                ui.colored_label(ui.visuals().warn_fg_color, text);
                            }
                        }
                        if self.confirm_pack_remove.as_deref() == Some(p.id.as_str()) {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Delete this pack from the folder?");
                                let r = ui.button("Remove");
                                #[cfg(test)]
                                {
                                    self.packs_layout.confirm_remove = Some(r.rect);
                                }
                                if r.clicked() {
                                    acts.push(Act::Remove(p.id.clone()));
                                }
                                if ui.button("Cancel").clicked() {
                                    acts.push(Act::CancelRemove);
                                }
                            });
                        } else {
                            let r = ui.button("Remove…");
                            #[cfg(test)]
                            self.packs_layout.removes.push((p.id.clone(), r.rect));
                            if r.clicked() {
                                acts.push(Act::AskRemove(p.id.clone()));
                            }
                        }
                    }
                    let missing = self.packs.missing_requested();
                    if !missing.is_empty() {
                        ui.separator();
                        ui.weak(format!(
                            "Enabled but not in this folder (kept for later): {}",
                            missing.join(", ")
                        ));
                    }
                });
            #[cfg(test)]
            {
                self.packs_layout.viewport = Some(scroll.inner_rect);
            }
            #[cfg(not(test))]
            let _ = scroll;
            ui.add_space(6.0);
            let r = ui.button("Done");
            #[cfg(test)]
            {
                self.packs_layout.done = Some(r.rect);
            }
            r.clicked()
        });
        for act in acts {
            match act {
                Act::Toggle(id, on) => self.set_pack_enabled(&id, on),
                Act::AskRemove(id) => self.confirm_pack_remove = Some(id),
                Act::Remove(id) => self.remove_pack(&id),
                Act::CancelRemove => self.confirm_pack_remove = None,
                Act::Install => {
                    if let Some(dir) = rfd::FileDialog::new()
                        .set_title("Install Data Pack from Folder")
                        .pick_folder()
                    {
                        self.install_pack_from(&dir);
                    }
                }
                Act::ChooseDir => {
                    let mut d = rfd::FileDialog::new().set_title("Data Packs Folder");
                    if let Some(cur) = self.pack_dir() {
                        d = d.set_directory(cur);
                    }
                    if let Some(dir) = d.pick_folder() {
                        self.set_custom_pack_dir(Some(dir));
                    }
                }
                Act::DefaultDir => self.set_custom_pack_dir(None),
                Act::Refresh => {
                    self.refresh_packs();
                    self.pack_message = Some("Folder re-checked".to_owned());
                }
            }
        }
        if modal.inner || modal.should_close() {
            self.show_packs = false;
            self.confirm_pack_remove = None;
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        self.duplicates_panel(ctx);
        self.merge_dialog(ctx);
        self.relationship_panel(ctx);
        self.validation_panel(ctx);
        self.timeline_panel(ctx);
        self.warnings_panel(ctx);
        self.about_dialog(ctx);
        self.modules_dialog(ctx);
        self.packs_dialog(ctx);
        self.privacy_export_dialog(ctx);
        self.add_choice_dialog(ctx);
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

        if let Some(r) = &self.confirm_recover {
            let mut decision = None;
            let modal = egui::Modal::new(egui::Id::unique("confirm_recover")).show(ctx, |ui| {
                ui.heading("Recover from backup?");
                ui.label(format!("Could not open {}:\n{}", r.path.display(), r.error));
                ui.label(format!(
                    "A backup from before the last save is available ({}, {} people). \
                     Open it instead? Nothing is changed on disk until you save.",
                    display_file(&r.backup),
                    r.document.len()
                ));
                ui.horizontal(|ui| {
                    if ui.button("Open Backup").clicked() {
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
            match decision {
                Some(true) => self.recover_from_backup(),
                Some(false) => self.decline_recovery(),
                None => {}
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
        self.frame_ui(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(crate::theme::STORAGE_KEY, self.theme.key().to_owned());
        storage.set_string(AUTO_FORMAT_PLACES_KEY, self.auto_format_places.to_string());
        storage.set_string(MINIMAP_KEY, self.show_minimap.to_string());
        storage.set_string(PORTRAITS_KEY, self.show_portraits.to_string());
        storage.set_string(MODULES_KEY, self.enabled_modules_for_storage());
        storage.set_string(PACKS_KEY, self.enabled_packs_for_storage());
        storage.set_string(PACK_DIR_KEY, self.pack_dir_for_storage());
    }

    /// Only settings (and window geometry) persist, not egui widget state.
    fn persist_egui_memory(&self) -> bool {
        false
    }
}

impl LineageApp {
    /// One UI frame (separate from [`eframe::App::ui`] so tests can drive it).
    /// The bottom bar: the status message, the warnings button if any, and
    /// the shortcut hint on the right. The hint and button get their room
    /// first, and the message is cut to what is left (full text on hover),
    /// so the parts never overlap; on a narrow window the hint shortens or
    /// goes away so the message stays readable.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let spacing = ui.spacing().item_spacing.x;
            let text_width = |ui: &egui::Ui, text: &str, style: egui::TextStyle| {
                egui::WidgetText::from(text)
                    .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, style)
                    .size()
                    .x
            };
            let warnings = self.has_warnings().then(|| {
                if self.import_warnings.is_empty() {
                    format!("⚠ {} export note(s)…", self.export_notes.len())
                } else {
                    format!("⚠ {} import warning(s)…", self.import_warnings.len())
                }
            });
            let warnings_width = warnings.as_deref().map_or(0.0, |label| {
                text_width(ui, label, egui::TextStyle::Button)
                    + 2.0 * ui.spacing().button_padding.x
                    + spacing
            });
            let (hint, status_width) =
                status_bar_split(ui.available_width(), warnings_width, spacing, |hint| {
                    text_width(ui, hint, egui::TextStyle::Body)
                });

            let height = ui.spacing().interact_size.y;
            let status = ui
                .allocate_ui_with_layout(
                    vec2(status_width, height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_max_width(status_width);
                        ui.add(
                            egui::Label::new(&self.status)
                                .truncate()
                                .show_tooltip_when_elided(false),
                        )
                        .on_hover_text(&self.status)
                    },
                )
                .inner;
            #[cfg(test)]
            {
                self.status_layout = StatusLayout {
                    status: Some(status.rect),
                    ..StatusLayout::default()
                };
            }
            #[cfg(not(test))]
            let _ = status;

            if let Some(label) = warnings {
                let button = ui
                    .button(egui::RichText::new(label).color(self.palette().warning))
                    .on_hover_text("Show the full, copyable list");
                #[cfg(test)]
                {
                    self.status_layout.warnings = Some(button.rect);
                }
                if button.clicked() {
                    self.show_warnings = true;
                }
            }
            if let Some(hint) = hint {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint =
                        ui.add(egui::Label::new(egui::RichText::new(hint).weak()).truncate());
                    #[cfg(test)]
                    {
                        self.status_layout.hint = Some(hint.rect);
                    }
                    #[cfg(not(test))]
                    let _ = hint;
                });
            }
        });
    }

    fn frame_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.theme_applied != Some(self.theme) {
            self.theme.apply(&ctx);
            self.theme_applied = Some(self.theme);
        }
        for action in self.poll_menu() {
            self.dispatch(&ctx, action);
        }
        if !self.modal_open() {
            self.handle_shortcuts(&ctx);
        }
        self.handle_close(&ctx);
        self.text_focus = None;

        let pal = self.palette();
        egui::Panel::top("ribbon")
            .frame(egui::Frame::new().fill(pal.ribbon_bar))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                self.ribbon(ui);
            });
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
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
            self.end_text_edit_on_blur();
        }

        self.dialogs(&ctx);
        // A typing step may still restore the redo branch if it turns out
        // to be a no-op. All other steps can drop discarded assets now.
        if self.text_edit.is_none() {
            self.finish_history_step();
        }
        self.update_title(&ctx);
        self.sync_menu(&ctx);
    }
}

/// Height of the ribbon's tool area: one tall button, or two stacked
/// small ones.
const RIBBON_TOOL_HEIGHT: f32 = 48.0;
/// Clear space between the tool buttons and the group captions below.
const RIBBON_LABEL_GAP: f32 = 7.0;
/// Space left and right of a group's controls, inside its dividers.
const RIBBON_GROUP_PAD: f32 = 10.0;
/// Width of the slot holding the line between two groups.
const RIBBON_DIVIDER_WIDTH: f32 = 9.0;
/// Space between neighbouring columns of controls in a group.
const RIBBON_COLUMN_GAP: f32 = 6.0;
/// Height of a small (stacked or compact) button.
const RIBBON_SMALL_HEIGHT: f32 = 22.0;
/// Vertical space between stacked small buttons.
const RIBBON_STACK_GAP: f32 = 4.0;
/// Most small buttons stacked in one column.
const RIBBON_STACK_ROWS: usize = 2;
const RIBBON_LARGE_ICON: f32 = 24.0;
const RIBBON_SMALL_ICON: f32 = 16.0;

/// How a ribbon control is drawn, Office style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemSize {
    /// Tall: icon above its label. Primary commands.
    Large,
    /// Icon left of its label, stacked two to a column. Secondary pairs.
    Small,
    /// Butted together into one segmented control (the zoom row).
    Compact,
}

fn item_size(item: RibbonItem) -> ItemSize {
    match item {
        RibbonItem::Action(
            MenuAction::Save | MenuAction::SaveAs | MenuAction::Undo | MenuAction::Redo,
        ) => ItemSize::Small,
        RibbonItem::Action(MenuAction::ZoomOut | MenuAction::ZoomIn) | RibbonItem::ZoomLevel => {
            ItemSize::Compact
        }
        RibbonItem::Focus(FocusMode::Ancestors | FocusMode::Descendants | FocusMode::Lineage)
        | RibbonItem::ExpandAll => ItemSize::Small,
        _ => ItemSize::Large,
    }
}

/// Icon of a ribbon control; the theme toggle shows the theme it switches to.
fn ribbon_item_icon(item: RibbonItem, theme: Theme) -> RibbonIcon {
    match item {
        RibbonItem::Action(action) => match action {
            MenuAction::New => RibbonIcon::New,
            MenuAction::Open => RibbonIcon::Open,
            MenuAction::Save => RibbonIcon::Save,
            MenuAction::SaveAs => RibbonIcon::SaveAs,
            MenuAction::Undo => RibbonIcon::Undo,
            MenuAction::Redo => RibbonIcon::Redo,
            MenuAction::FitAll => RibbonIcon::FitAll,
            MenuAction::ZoomOut => RibbonIcon::ZoomOut,
            MenuAction::ZoomIn => RibbonIcon::ZoomIn,
            MenuAction::FindRelationship => RibbonIcon::FindRelationship,
            MenuAction::FindDuplicates => RibbonIcon::FindDuplicates,
            MenuAction::ValidateTree => RibbonIcon::ValidateTree,
            MenuAction::Timeline => RibbonIcon::Timeline,
            MenuAction::ImportGedcom => RibbonIcon::ImportGedcom,
            MenuAction::ExportGedcom => RibbonIcon::ExportGedcom,
            MenuAction::ExportPrivate => RibbonIcon::PrivateCopy,
            MenuAction::GoToHome => RibbonIcon::HomePerson,
            MenuAction::ToggleMinimap => RibbonIcon::Minimap,
            MenuAction::Modules => RibbonIcon::Modules,
            MenuAction::DataPacks => RibbonIcon::DataPacks,
            MenuAction::ToggleTheme => match theme.toggled() {
                Theme::Light => RibbonIcon::LightTheme,
                Theme::Dark => RibbonIcon::DarkTheme,
            },
            _ => RibbonIcon::Settings,
        },
        RibbonItem::AddPerson => RibbonIcon::AddPerson,
        RibbonItem::ZoomLevel => RibbonIcon::ZoomReset,
        RibbonItem::ExportImage => RibbonIcon::ExportImage,
        RibbonItem::Settings => RibbonIcon::Settings,
        RibbonItem::Focus(mode) => match mode {
            FocusMode::All => RibbonIcon::FocusAll,
            FocusMode::Ancestors => RibbonIcon::FocusAncestors,
            FocusMode::Descendants => RibbonIcon::FocusDescendants,
            FocusMode::Lineage => RibbonIcon::FocusLineage,
        },
        RibbonItem::ExpandAll => RibbonIcon::ExpandAll,
        RibbonItem::Succession => RibbonIcon::Succession,
        RibbonItem::HouseFilter => RibbonIcon::HouseFilter,
    }
}

/// Width of a ribbon control whose label is `text_width` wide.
fn ribbon_item_width(item: RibbonItem, size: ItemSize, text_width: f32) -> f32 {
    match (size, item) {
        (ItemSize::Large, _) => (text_width + 16.0).max(60.0),
        (ItemSize::Small, _) => 5.0 + RIBBON_SMALL_ICON + 6.0 + text_width + 8.0,
        (ItemSize::Compact, RibbonItem::ZoomLevel) => {
            5.0 + RIBBON_SMALL_ICON + 4.0 + text_width + 7.0
        }
        (ItemSize::Compact, _) => 26.0,
    }
}

/// One group's controls laid out, before it is placed in the body.
struct GroupPlan {
    /// Width of the controls.
    content: f32,
    /// Smallest width of the whole group, padding and caption included.
    natural: f32,
    /// Controls and their rects, relative to the controls' top left.
    items: Vec<(RibbonItem, ItemSize, Rect)>,
    label_height: f32,
}

/// Lays a group's controls out in columns: each tall button is a column,
/// runs of small buttons stack two to a column, and runs of compact
/// buttons share one centred row. Returns the controls' width and rects
/// relative to their top left; `width_of` measures one control.
fn layout_group(
    items: &[RibbonItem],
    width_of: impl Fn(RibbonItem, ItemSize) -> f32,
) -> (f32, Vec<(RibbonItem, ItemSize, Rect)>) {
    let mut out = Vec::with_capacity(items.len());
    let mut x = 0.0;
    let mut i = 0;
    while i < items.len() {
        let size = item_size(items[i]);
        let mut j = i + 1;
        let max_run = match size {
            ItemSize::Large => 1,
            ItemSize::Small => RIBBON_STACK_ROWS,
            ItemSize::Compact => usize::MAX,
        };
        while j < items.len() && item_size(items[j]) == size && j - i < max_run {
            j += 1;
        }
        let run = &items[i..j];
        if i > 0 {
            x += RIBBON_COLUMN_GAP;
        }
        match size {
            ItemSize::Large => {
                let w = width_of(run[0], size);
                let r = Rect::from_min_size(pos2(x, 0.0), vec2(w, RIBBON_TOOL_HEIGHT));
                out.push((run[0], size, r));
                x += w;
            }
            ItemSize::Small => {
                let w = run.iter().map(|&it| width_of(it, size)).fold(0.0, f32::max);
                let rows = run.len() as f32;
                let h = rows * RIBBON_SMALL_HEIGHT + (rows - 1.0) * RIBBON_STACK_GAP;
                let mut y = (RIBBON_TOOL_HEIGHT - h) / 2.0;
                for &it in run {
                    let r = Rect::from_min_size(pos2(x, y), vec2(w, RIBBON_SMALL_HEIGHT));
                    out.push((it, size, r));
                    y += RIBBON_SMALL_HEIGHT + RIBBON_STACK_GAP;
                }
                x += w;
            }
            ItemSize::Compact => {
                let y = (RIBBON_TOOL_HEIGHT - RIBBON_SMALL_HEIGHT) / 2.0;
                for &it in run {
                    let w = width_of(it, size);
                    let r = Rect::from_min_size(pos2(x, y), vec2(w, RIBBON_SMALL_HEIGHT));
                    out.push((it, size, r));
                    x += w;
                }
            }
        }
        i = j;
    }
    (x, out)
}

/// Icon colours of the ribbon in a palette.
fn ribbon_icon_colors(pal: &Palette) -> IconColors {
    IconColors {
        ink: pal.text,
        accent: pal.ribbon_accent,
        accent2: pal.path_highlight,
    }
}

/// Outline of the keyboard-focused ribbon button.
fn ribbon_focus_stroke(pal: &Palette) -> Stroke {
    Stroke::new(2.0, pal.ribbon_accent)
}

/// A flat Office-style ribbon button with a painted icon: frameless until
/// hovered. `text` is the visible label (none for icon-only buttons);
/// `name` is what screen readers announce.
#[allow(clippy::too_many_arguments)]
fn ribbon_button(
    ui: &mut egui::Ui,
    id: egui::Id,
    rect: Rect,
    size: ItemSize,
    icon: RibbonIcon,
    text: Option<&str>,
    name: &str,
    enabled: bool,
    active: bool,
    pal: &Palette,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(rect, id, sense);
    resp.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::Role::Button, enabled, name);
        info.selected = active.then_some(true);
        info
    });
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let painter = ui.painter();
    let widgets = &ui.visuals().widgets;
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    if enabled && (resp.is_pointer_button_down_on() || open) {
        // The hover fill keeps icons readable; the outline marks the press.
        painter.rect(
            rect,
            CornerRadius::same(4),
            widgets.hovered.weak_bg_fill,
            widgets.active.bg_stroke,
            StrokeKind::Inside,
        );
    } else if enabled && resp.hovered() {
        painter.rect(
            rect,
            CornerRadius::same(4),
            widgets.hovered.weak_bg_fill,
            widgets.hovered.bg_stroke,
            StrokeKind::Inside,
        );
    } else if active {
        // A toggle that is on (minimap shown, the current focus).
        painter.rect(
            rect,
            CornerRadius::same(4),
            pal.card_selected,
            Stroke::new(1.0, pal.selection_stroke),
            StrokeKind::Inside,
        );
    }
    // Keyboard focus gets its own accent ring, hovered or not.
    if enabled && resp.has_focus() {
        painter.rect_stroke(
            rect,
            CornerRadius::same(4),
            ribbon_focus_stroke(pal),
            StrokeKind::Inside,
        );
    }
    let mut colors = ribbon_icon_colors(pal);
    let mut text_color = pal.text;
    if !enabled {
        colors = colors.disabled();
        text_color = pal.ribbon_label.gamma_multiply(0.6);
    }
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = text.map(|t| painter.layout_no_wrap(t.into(), font, text_color));
    match size {
        ItemSize::Large => {
            let icon_rect = Rect::from_center_size(
                pos2(rect.center().x, rect.top() + 3.0 + RIBBON_LARGE_ICON / 2.0),
                vec2(RIBBON_LARGE_ICON, RIBBON_LARGE_ICON),
            );
            ribbon_icons::paint(painter, icon_rect, icon, colors);
            if let Some(g) = galley {
                let top = icon_rect.bottom() + 3.0;
                painter.galley(pos2(rect.center().x - g.size().x / 2.0, top), g, text_color);
            }
        }
        ItemSize::Small | ItemSize::Compact => {
            let icon_rect = match galley {
                Some(_) => Rect::from_center_size(
                    pos2(rect.left() + 5.0 + RIBBON_SMALL_ICON / 2.0, rect.center().y),
                    vec2(RIBBON_SMALL_ICON, RIBBON_SMALL_ICON),
                ),
                None => Rect::from_center_size(
                    rect.center(),
                    vec2(RIBBON_SMALL_ICON, RIBBON_SMALL_ICON),
                ),
            };
            ribbon_icons::paint(painter, icon_rect, icon, colors);
            if let Some(g) = galley {
                let gap = if size == ItemSize::Small { 6.0 } else { 4.0 };
                let at = pos2(icon_rect.right() + gap, rect.center().y - g.size().y / 2.0);
                painter.galley(at, g, text_color);
            }
        }
    }
    resp
}

/// The collapse / expand button: a painted chevron pointing up while the
/// body is shown and down while it is collapsed.
fn ribbon_chevron(ui: &mut egui::Ui, pal: &Palette, expanded: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0, 22.0), Sense::click());
    let hint = if expanded {
        "Collapse the ribbon"
    } else {
        "Expand the ribbon"
    };
    let resp = resp.on_hover_text(hint);
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&resp);
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(4), visuals.weak_bg_fill);
        }
        let c = rect.center();
        let (dx, dy) = (4.5, if expanded { -2.25 } else { 2.25 });
        let points = vec![
            pos2(c.x - dx, c.y - dy),
            pos2(c.x, c.y + dy),
            pos2(c.x + dx, c.y - dy),
        ];
        ui.painter().add(egui::Shape::line(
            points,
            Stroke::new(
                1.5,
                if resp.hovered() {
                    pal.text
                } else {
                    pal.ribbon_label
                },
            ),
        ));
    }
    resp
}

/// Text of a ribbon control.
fn ribbon_item_label(item: RibbonItem, theme: Theme, zoom: f32) -> String {
    match item {
        RibbonItem::Action(action) => match action {
            MenuAction::New => "New".into(),
            MenuAction::Open => "Open…".into(),
            MenuAction::Save => "Save".into(),
            MenuAction::SaveAs => "Save As…".into(),
            MenuAction::Undo => "Undo".into(),
            MenuAction::Redo => "Redo".into(),
            MenuAction::FitAll => "Fit All".into(),
            MenuAction::ZoomOut => "−".into(),
            MenuAction::ZoomIn => "+".into(),
            MenuAction::FindRelationship => "Find Relationship…".into(),
            MenuAction::FindDuplicates => "Find Duplicates…".into(),
            MenuAction::ValidateTree => "Validate Tree…".into(),
            MenuAction::Timeline => "Timeline…".into(),
            MenuAction::ImportGedcom => "Import GEDCOM…".into(),
            MenuAction::ExportGedcom => "Export GEDCOM…".into(),
            MenuAction::ExportPrivate => "Private Copy…".into(),
            MenuAction::ToggleMinimap => "Minimap".into(),
            MenuAction::Modules => "Modules…".into(),
            MenuAction::DataPacks => "Data Packs…".into(),
            MenuAction::GoToHome => "Go to Home".into(),
            MenuAction::ToggleTheme => format!("{} Theme", theme.toggled().label()),
            other => format!("{other:?}"),
        },
        RibbonItem::AddPerson => "+ Person".into(),
        RibbonItem::ZoomLevel => format!("{:.0}%", zoom * 100.0),
        RibbonItem::ExportImage => "Export Image / PDF…".into(),
        RibbonItem::Settings => "Settings…".into(),
        RibbonItem::Focus(mode) => match mode {
            FocusMode::All => "Whole Tree",
            FocusMode::Ancestors => "Ancestors",
            FocusMode::Descendants => "Descendants",
            FocusMode::Lineage => "Lineage",
        }
        .into(),
        RibbonItem::ExpandAll => "Expand All".into(),
        RibbonItem::Succession => "Succession".into(),
        RibbonItem::HouseFilter => "House Filter".into(),
    }
}

/// The status line of an installed pack in the Data Packs… dialog, and
/// whether it is a healthy state.
fn pack_status_line(packs: &PackManager, p: &lineage_core::InstalledPack) -> (String, bool) {
    match &p.status {
        PackStatus::Verified => {}
        PackStatus::InvalidManifest(e) => return (format!("⚠ Invalid manifest: {e}"), false),
        PackStatus::IntegrityFailed(e) => return (format!("⚠ Integrity check failed: {e}"), false),
        PackStatus::Incompatible(e) => return (format!("⚠ Incompatible: {e}"), false),
    }
    if packs.is_active(&p.id) {
        return ("✔ Verified · enabled".to_owned(), true);
    }
    match packs.issue(&p.id) {
        Some(
            issue @ (PackIssue::MissingDependency { .. }
            | PackIssue::Conflict(_)
            | PackIssue::DependencyCycle),
        ) => (format!("⚠ Enabled but inactive: {issue}"), false),
        _ => ("✔ Verified · disabled".to_owned(), true),
    }
}

/// What place suggestions get from an enabled gazetteer pack: its place
/// count and dataset versions, or why it was left out (and `false`).
fn gazetteer_status_line(load: &GazetteerLoad, id: &str) -> Option<(String, bool)> {
    if let Some(e) = load.error(id) {
        return Some((
            format!("⚠ Place data not used: {e} — place suggestions fall back to the built-in gazetteer"),
            false,
        ));
    }
    let info = load.info(id)?;
    let mut line = format!(
        "{} place{} in place suggestions",
        info.entries,
        if info.entries == 1 { "" } else { "s" }
    );
    for d in &info.datasets {
        line.push_str(&format!(" · Dataset: {} {}", d.name, d.version));
        if let Some(src) = &d.source {
            line.push_str(&format!(" ({src})"));
        }
    }
    Some((line, true))
}

/// Tooltip of a ribbon button, naming its shortcut.
fn ribbon_action_hint(action: MenuAction, theme: Theme) -> String {
    match action {
        MenuAction::New => "New tree (Ctrl/Cmd+N)".into(),
        MenuAction::Open => "Open a .lineage file (Ctrl/Cmd+O)".into(),
        MenuAction::Save => "Save (Ctrl/Cmd+S)".into(),
        MenuAction::SaveAs => "Save as (Shift+Ctrl/Cmd+S)".into(),
        MenuAction::Undo => "Undo (Ctrl/Cmd+Z)".into(),
        MenuAction::Redo => "Redo (Shift+Ctrl/Cmd+Z or Ctrl/Cmd+Y)".into(),
        MenuAction::FitAll => "Show the whole tree (Ctrl/Cmd+0)".into(),
        MenuAction::ZoomOut => "Zoom out".into(),
        MenuAction::ZoomIn => "Zoom in".into(),
        MenuAction::FindRelationship => {
            "Show how two people are related and highlight the path".into()
        }
        MenuAction::FindDuplicates => "List people who may have been entered twice".into(),
        MenuAction::ValidateTree => {
            "Check relationships and dates for errors and implausibilities; nothing is \
             changed automatically"
                .into()
        }
        MenuAction::GoToHome => {
            "Select the Home Person and centre the view on them; set one in the Inspector".into()
        }
        MenuAction::Timeline => {
            "Lifespans and marriages on a year axis for the selected family, ancestors, \
             descendants or the whole tree; uncertain dates are hatched"
                .into()
        }
        MenuAction::ImportGedcom => "Replace this tree with a GEDCOM 5.5.1 / 7.0 file".into(),
        MenuAction::ExportGedcom => "Save a copy as GEDCOM 5.5.1 (.ged)".into(),
        MenuAction::ExportPrivate => {
            "Export a copy with living people redacted, left out or anonymized, as GEDCOM, SVG, \
             PNG or PDF. Your .lineage file is not changed"
                .into()
        }
        MenuAction::ToggleMinimap => {
            "Show or hide the overview map in the canvas corner; click or drag it to move \
             the view"
                .into()
        }
        MenuAction::ToggleTheme => format!(
            "Switch to the {} theme (Shift+Ctrl/Cmd+L)",
            theme.toggled().label().to_lowercase()
        ),
        MenuAction::Modules => {
            "Turn optional features such as Dynasty (houses, titles, rulers) on or off".into()
        }
        MenuAction::DataPacks => {
            "Install, enable or remove data packs (place lists, calendars, themes, name \
             dictionaries) from local folders"
                .into()
        }
        _ => String::new(),
    }
}

/// Cards show their text (and collapse badges) from this zoom up.
const CARD_TEXT_MIN_ZOOM: f32 = 0.25;
const PORTRAIT_UV: Rect = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
/// Screen pixels the culling rect extends past the canvas, so strokes
/// and highlight outlines straddling the edge are never clipped early.
const CULL_MARGIN_PX: f32 = 8.0;
/// How fast a minimap click glides the camera (per second, exponential).
const MINIMAP_GLIDE_RATE: f32 = 14.0;
/// Largest size of the minimap.
const MINIMAP_SIZE: egui::Vec2 = vec2(200.0, 130.0);
/// Space between the minimap and the canvas edges.
const MINIMAP_MARGIN: f32 = 12.0;
/// Space between the minimap frame and the tree drawn in it.
const MINIMAP_PAD: f32 = 6.0;

/// Where the minimap goes: the canvas's bottom-right corner, or nowhere
/// when the canvas is too small to share.
fn minimap_rect(canvas: Rect) -> Option<Rect> {
    let room = MINIMAP_SIZE + vec2(2.0 * MINIMAP_MARGIN, 2.0 * MINIMAP_MARGIN);
    if canvas.width() < 1.6 * room.x || canvas.height() < 1.6 * room.y {
        return None;
    }
    let max = canvas.max - vec2(MINIMAP_MARGIN, MINIMAP_MARGIN);
    Some(Rect::from_min_max(max - MINIMAP_SIZE, max))
}

/// Maps layout (world) coordinates into the minimap and back, fitting the
/// tree's bounds centred in the map.
#[derive(Debug, Clone, Copy)]
struct MinimapTransform {
    origin: Pos2,
    world_min: Pos2,
    scale: f32,
}

impl MinimapTransform {
    fn new(map: Rect, bounds: lineage_core::Rect) -> Self {
        let inner = map.shrink(MINIMAP_PAD);
        let (bw, bh) = (bounds.w.max(1.0), bounds.h.max(1.0));
        let scale = (inner.width() / bw).min(inner.height() / bh);
        Self {
            origin: inner.center() - vec2(bw, bh) * scale / 2.0,
            world_min: pos2(bounds.x, bounds.y),
            scale,
        }
    }

    fn to_map(self, world: Pos2) -> Pos2 {
        self.origin + (world - self.world_min) * self.scale
    }

    fn to_world(self, map: Pos2) -> Pos2 {
        self.world_min + (map - self.origin) / self.scale
    }

    fn rect_to_map(self, r: lineage_core::Rect) -> Rect {
        Rect::from_min_size(self.to_map(pos2(r.x, r.y)), vec2(r.w, r.h) * self.scale)
    }
}

/// A collapse badge on the bottom edge of `card` (screen space), wide
/// enough for a label of `chars` characters.
fn collapse_badge_rect(card: Rect, zoom: f32, chars: usize) -> Rect {
    let h = (18.0 * zoom).clamp(14.0, 22.0);
    let w = h.max(h * 0.5 + chars as f32 * h * 0.42);
    Rect::from_center_size(card.center_bottom(), vec2(w, h))
}

/// Colour of a card's small "title · house" line: muted, except on a
/// selected card, whose tinted fill needs the stronger selected text
/// colour to keep WCAG AA (4.5:1) contrast at that size.
fn subtitle_color(pal: &Palette, selected: bool) -> Color32 {
    if selected {
        pal.selected_text
    } else {
        pal.weak_text
    }
}

/// Fill, text and outline of a collapse badge.
fn badge_colors(pal: &Palette, collapsed: bool, hovered: bool) -> (Color32, Color32, Stroke) {
    if collapsed {
        let stroke = if hovered {
            Stroke::new(1.5, pal.text)
        } else {
            Stroke::NONE
        };
        (pal.selection_stroke, pal.card_fill, stroke)
    } else {
        let fill = if hovered {
            pal.card_selected
        } else {
            pal.card_fill
        };
        (fill, pal.text, Stroke::new(1.0, pal.selection_stroke))
    }
}

/// The inspector's "Dynasty & Title" section: House (completing the
/// tree's houses), Title / Epithet, and the "Ruler / Succession" box.
/// Text edits go through `track` like the other person fields (and so
/// join their typing sessions); a toggled box is returned, to be applied
/// as its own undo step.
fn dynasty_fields(
    ui: &mut egui::Ui,
    data: &mut PersonData,
    houses: &[String],
    track: &mut impl FnMut(&egui::Response, TextField),
) -> (Option<bool>, Rect) {
    let mut checkbox = Rect::NOTHING;
    ui.add_space(6.0);
    ui.strong("Dynasty & Title");
    let mut toggled = None;
    egui::Grid::new("dynasty_fields")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .show(ui, |ui| {
            ui.label("House");
            let r = house_field(ui, &mut data.house, houses);
            track(&r, TextField::House);
            ui.end_row();
            ui.label("Title / Epithet");
            let r = ui.add(
                egui::TextEdit::singleline(&mut data.title)
                    .id(TextField::Title.widget_id())
                    .hint_text("e.g. King of Wessex, the Great")
                    .desired_width(f32::INFINITY),
            );
            track(&r, TextField::Title);
            ui.end_row();
            ui.label("");
            let mut ruler = data.is_ruler;
            let r = ui.checkbox(&mut ruler, "Ruler / Succession").on_hover_text(
                "Marks a ruler: a crown on the card, and part of the succession \
                     line when Explore → Succession is on",
            );
            checkbox = r.rect;
            if r.changed() {
                toggled = Some(ruler);
            }
            ui.end_row();
        });
    (toggled, checkbox)
}

/// Corners of a five-pointed star of radius `outer` around `center`, for
/// the Home Person badge.
fn star_points(center: Pos2, outer: f32) -> Vec<Pos2> {
    let inner = outer * 0.42;
    (0..10)
        .map(|i| {
            let radius = if i % 2 == 0 { outer } else { inner };
            let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            pos2(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            )
        })
        .collect()
}

/// Whether `path` names a GEDCOM file, by its extension (any case).
/// A button of the inspector's "Name parts" section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameAction {
    /// Drop the override so the parts follow the name again.
    ResetParts,
    /// Rewrite the name from the overriding parts.
    NameFromParts,
}

/// The "Name parts" section: one field per structured part, showing the
/// override if there is one and else the parts parsed from the name.
/// Typing in a part makes the parts an override and rebuilds the name from
/// them (in that field's typing session). Returns a clicked button.
fn name_parts_fields(
    ui: &mut egui::Ui,
    data: &mut PersonData,
    track: &mut impl FnMut(&egui::Response, TextField),
) -> Option<NameAction> {
    let mut parts = data.structured_name();
    let mut action = None;
    egui::Grid::new("name_part_fields")
        .num_columns(2)
        .spacing([8.0, 4.0])
        .show(ui, |ui| {
            for part in NamePart::ALL {
                let field = TextField::NamePart(part);
                ui.label(part.label())
                    .on_hover_text(format!("GEDCOM {}", part.gedcom_tag()));
                let r = ui.add(
                    egui::TextEdit::singleline(parts.get_mut(part))
                        .id(field.widget_id())
                        .desired_width(f32::INFINITY),
                );
                if r.changed() {
                    data.set_name_part(part, parts.get(part));
                }
                track(&r, field);
                ui.end_row();
            }
        });
    if data.has_name_override() {
        if !data.name_parts_match_name() {
            ui.label(
                egui::RichText::new("The parts no longer match the name.")
                    .color(ui.visuals().warn_fg_color),
            );
        }
        ui.horizontal_wrapped(|ui| {
            if !data.name_parts_match_name()
                && ui
                    .button("Use parts as name")
                    .on_hover_text("Rebuild the name from these parts")
                    .clicked()
            {
                action = Some(NameAction::NameFromParts);
            }
            if ui
                .button("Reset to automatic")
                .on_hover_text("Forget these parts and derive them from the name")
                .clicked()
            {
                action = Some(NameAction::ResetParts);
            }
        });
    } else {
        ui.weak("Derived from the name; edit a part to override.");
    }
    action
}

fn is_gedcom_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        e.eq_ignore_ascii_case(GEDCOM_EXTENSION) || e.eq_ignore_ascii_case("gedcom")
    })
}

/// The text of a person's own inspector field.
fn person_field(data: &PersonData, field: TextField) -> Option<&String> {
    Some(match field {
        TextField::Name => &data.name,
        TextField::Birth => &data.birth,
        TextField::BirthPlace => &data.birth_place,
        TextField::Death => &data.death,
        TextField::DeathPlace => &data.death_place,
        TextField::Notes => &data.notes,
        TextField::House => &data.house,
        TextField::Title => &data.title,
        // Name parts also rewrite the name, so they are never copied alone.
        TextField::NamePart(_) | TextField::MarriageDate(_) | TextField::MarriagePlace(_) => {
            return None
        }
    })
}

fn person_field_mut(data: &mut PersonData, field: TextField) -> Option<&mut String> {
    Some(match field {
        TextField::Name => &mut data.name,
        TextField::Birth => &mut data.birth,
        TextField::BirthPlace => &mut data.birth_place,
        TextField::Death => &mut data.death,
        TextField::DeathPlace => &mut data.death_place,
        TextField::Notes => &mut data.notes,
        TextField::House => &mut data.house,
        TextField::Title => &mut data.title,
        TextField::NamePart(_) | TextField::MarriageDate(_) | TextField::MarriagePlace(_) => {
            return None
        }
    })
}

/// A single-line place field with a suggestion popup below it: tree places
/// and gazetteer matches for the text typed so far. Up/Down select, Enter
/// or Tab (or a click) accepts, Escape hides the popup until the text
/// changes. An accepted suggestion replaces the whole text and is reported
/// as a change of the returned response, so it joins the typing session.
fn place_field(
    ui: &mut egui::Ui,
    text: &mut String,
    field: TextField,
    places: &PlaceCompleter,
) -> egui::Response {
    let output = egui::CompletionPopup::new(field.widget_id())
        // The whole text before the cursor is the query.
        .word_boundary(|_| false)
        .align(egui::RectAlign::BOTTOM_START)
        .show(
            ui,
            egui::TextEdit::singleline(text).desired_width(f32::INFINITY),
            |query| {
                // Only complete while typing at the end of the text, since
                // accepting replaces everything before the cursor.
                if query.word_range.end.0 != query.text.chars().count() {
                    return Vec::new();
                }
                places
                    .suggest(query.text)
                    .into_iter()
                    .map(place_suggestion_row)
                    .collect()
            },
        );
    let mut response = output.text_edit.response.response;
    if output.accepted.is_some() {
        response.mark_changed();
    }
    response
}

/// Most suggestions shown below the House field.
const HOUSE_SUGGESTION_LIMIT: usize = 8;

/// Houses of the tree matching `query` for the House field's popup:
/// prefix matches first, then other substring matches, each in the
/// tree's (sorted) order; the exact text typed is not suggested. A blank
/// query lists every house.
fn suggest_houses(query: &str, houses: &[String], limit: usize) -> Vec<String> {
    let q = lineage_core::normalize_house(query);
    let (mut prefix, mut inner) = (Vec::new(), Vec::new());
    for h in houses {
        let key = lineage_core::normalize_house(h);
        if key == q {
            continue;
        }
        if key.starts_with(&q) {
            prefix.push(h.clone());
        } else if key.contains(&q) {
            inner.push(h.clone());
        }
    }
    prefix.extend(inner);
    prefix.truncate(limit);
    prefix
}

/// The House field: a single-line field completing the houses already
/// used in the tree. Keys and acceptance work as in [`place_field`].
fn house_field(ui: &mut egui::Ui, text: &mut String, houses: &[String]) -> egui::Response {
    let output = egui::CompletionPopup::new(TextField::House.widget_id())
        .word_boundary(|_| false)
        .align(egui::RectAlign::BOTTOM_START)
        .show(
            ui,
            egui::TextEdit::singleline(text)
                .hint_text("e.g. House of Wessex")
                .desired_width(f32::INFINITY),
            |query| {
                if query.word_range.end.0 != query.text.chars().count() {
                    return Vec::new();
                }
                suggest_houses(query.text, houses, HOUSE_SUGGESTION_LIMIT)
                    .into_iter()
                    .map(egui::Suggestion::new)
                    .collect()
            },
        );
    let mut response = output.text_edit.response.response;
    if output.accepted.is_some() {
        response.mark_changed();
    }
    response
}

/// Hover text for a date field: what the typed date states and how certain it
/// is, in plain words. A blank field lists the forms that are understood.
fn date_hover_text(text: &str) -> String {
    let analysis = lineage_core::analyze_date(text);
    match analysis.certainty {
        lineage_core::DateCertainty::Empty => {
            "Type what is known, e.g. 15 Feb 1850, Abt 1850, Bet 1880 and 1890 or Bef 1900. \
             Uncertain dates are hatched on the timeline."
                .to_owned()
        }
        _ => format!("\"{}\": {}", text.trim(), analysis.description()),
    }
}

/// A single-line date field with a hint popup below it: the standard
/// form of the date typed so far, both readings of an ambiguous numeric
/// date (US month/day and day/month), and qualifier templates (`Abt`,
/// `Bef`, `Aft`, `Bet … and …`). Keys and acceptance work as in
/// [`place_field`].
fn date_field(ui: &mut egui::Ui, text: &mut String, field: TextField) -> egui::Response {
    let hover = date_hover_text(text.as_str());
    let output = egui::CompletionPopup::new(field.widget_id())
        .word_boundary(|_| false)
        .align(egui::RectAlign::BOTTOM_START)
        .show(
            ui,
            egui::TextEdit::singleline(text)
                .hint_text("e.g. 15 Feb 1850, Abt 1850")
                .desired_width(f32::INFINITY),
            |query| {
                if query.word_range.end.0 != query.text.chars().count() {
                    return Vec::new();
                }
                suggest_dates(query.text, DATE_SUGGESTION_LIMIT)
                    .into_iter()
                    .map(|s| egui::Suggestion::new(s.text).description(s.hint.label()))
                    .collect()
            },
        );
    let mut response = output.text_edit.response.response;
    if output.accepted.is_some() {
        response.mark_changed();
    }
    response.on_hover_text(hover)
}

/// Width of the person-name column of the Timeline window.
const TIMELINE_NAME_WIDTH: f32 = 170.0;
/// Height of one person's row, and of the axis header above the rows.
const TIMELINE_ROW_HEIGHT: f32 = 22.0;
const TIMELINE_AXIS_HEIGHT: f32 = 18.0;
/// Height of the lifespan bar within a row.
const TIMELINE_BAR_HEIGHT: f32 = 8.0;

/// The timeline a [`TimelinePanel`] was computed for: the document revision,
/// scope and anchor.
type TimelineKey = (u64, TimelineScope, Option<PersonId>);

/// State of the open "Timeline" window.
#[derive(Debug, Clone)]
struct TimelinePanel {
    scope: TimelineScope,
    /// The person the family, ancestor and descendant scopes are built around.
    anchor: Option<PersonId>,
    /// The timeline for the key it was computed at, recomputed when the key
    /// changes.
    data: Option<(TimelineKey, TimelineData)>,
    /// Scope buttons, name buttons and chart areas drawn in the last frame
    /// (tests only).
    #[cfg(test)]
    layout: TimelineLayout,
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
struct TimelineLayout {
    scopes: Vec<(TimelineScope, Rect)>,
    /// Name button and chart area of each dated row.
    rows: Vec<(PersonId, Rect, Rect)>,
    /// Name button of each person in the Unknown / undated lane.
    undated: Vec<(PersonId, Rect)>,
    /// The widget id of every person's name button, for keyboard focus.
    names: Vec<(PersonId, egui::Id)>,
}

/// What a click in the Timeline window asks for, applied after the window is
/// drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimelineAction {
    Scope(TimelineScope),
    /// Build the timeline around the person selected on the canvas.
    UseSelected,
    /// Select the person and centre the canvas on them.
    Jump(PersonId),
}

fn scope_hint(scope: TimelineScope) -> &'static str {
    match scope {
        TimelineScope::SelectedFamily => {
            "The anchor person, their parents, siblings, partners and children"
        }
        TimelineScope::Ancestors => "The anchor person and all their ancestors",
        TimelineScope::Descendants => "The anchor person and all their descendants",
        TimelineScope::WholeTree => "Everyone in the tree",
    }
}

/// The window's contents: scope buttons, the anchor line, the year axis with
/// one lifespan row per dated person, then the Unknown / undated lane.
/// Returns the one action clicked this frame, if any.
fn timeline_body(
    ui: &mut egui::Ui,
    pal: &'static Palette,
    panel: &mut TimelinePanel,
    doc: &TreeDocument,
    selected: Option<PersonId>,
) -> Option<TimelineAction> {
    let mut action = None;
    let scope = panel.scope;
    let anchor = panel.anchor;
    ui.horizontal_wrapped(|ui| {
        for s in TimelineScope::ALL {
            let r = ui
                .selectable_label(scope == s, s.label())
                .on_hover_text(scope_hint(s));
            #[cfg(test)]
            {
                panel.layout.scopes.push((s, r.rect));
            }
            if r.clicked() {
                action = Some(TimelineAction::Scope(s));
            }
        }
    });
    ui.horizontal(|ui| {
        if scope.needs_anchor() {
            match anchor.and_then(|a| doc.person(a)) {
                Some(p) => {
                    ui.label(format!("Centred on {}", p.display_name()));
                }
                None => {
                    ui.weak("Select a person on the tree, then press Use selected person.");
                }
            }
            let use_selected = ui
                .add_enabled(selected.is_some(), egui::Button::new("Use selected person"))
                .on_hover_text("Build the timeline around the person selected on the tree");
            if use_selected.clicked() {
                action = Some(TimelineAction::UseSelected);
            }
        } else {
            ui.weak("Everyone in the tree, on one year axis.");
        }
    });
    let Some((_, data)) = panel.data.as_ref() else {
        return action;
    };
    let dated = data.rows.len();
    let undated = data.undated.len();
    match data.axis {
        Some((lo, hi)) => ui.weak(format!(
            "{dated} dated · {undated} undated · years {lo} to {hi}"
        )),
        None => ui.weak(format!("{dated} dated · {undated} undated")),
    };
    ui.separator();
    if data.rows.is_empty() && data.undated.is_empty() {
        ui.weak(if scope.needs_anchor() && anchor.is_none() {
            "Nobody to show yet: choose a person on the tree."
        } else {
            "No people in this scope."
        });
        return action;
    }

    let axis = data.axis;
    let ticks = axis.map(timeline_view::ticks).unwrap_or_default();
    egui::ScrollArea::vertical()
        .id_salt("timeline_rows")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let chart_w =
                (ui.available_width() - TIMELINE_NAME_WIDTH - ui.spacing().item_spacing.x)
                    .max(160.0);
            let scale = axis.map(|a| YearScale::new(a, chart_w));
            ui.horizontal(|ui| {
                ui.add_space(TIMELINE_NAME_WIDTH);
                let (rect, _) =
                    ui.allocate_exact_size(vec2(chart_w, TIMELINE_AXIS_HEIGHT), Sense::hover());
                if let Some(scale) = &scale {
                    for &t in &ticks {
                        let x = rect.left() + scale.x(t as f32);
                        ui.painter().text(
                            pos2(x, rect.bottom()),
                            Align2::CENTER_BOTTOM,
                            t.to_string(),
                            FontId::proportional(11.0),
                            pal.weak_text,
                        );
                    }
                }
            });
            if data.rows.is_empty() {
                ui.weak("No dated people in this scope: see the Unknown / undated lane below.");
            }
            for row in &data.rows {
                let is_selected = selected == Some(row.person);
                ui.horizontal(|ui| {
                    let name = row_name(ui, row, is_selected);
                    if name.clicked() {
                        action = Some(TimelineAction::Jump(row.person));
                    }
                    let (rect, chart) =
                        ui.allocate_exact_size(vec2(chart_w, TIMELINE_ROW_HEIGHT), Sense::click());
                    if let (Some(scale), Some(axis)) = (&scale, axis) {
                        paint_row(ui.painter(), rect, scale, axis, row, &ticks, pal);
                    }
                    if chart.clicked() {
                        action = Some(TimelineAction::Jump(row.person));
                    }
                    chart.on_hover_ui(|ui| row_tooltip(ui, row));
                    #[cfg(test)]
                    {
                        panel.layout.rows.push((row.person, name.rect, rect));
                        panel.layout.names.push((row.person, name.id));
                    }
                });
            }
            if !data.undated.is_empty() {
                ui.add_space(8.0);
                ui.separator();
                ui.strong(format!("Unknown / undated ({})", data.undated.len()));
                ui.weak(
                    "Birth and death are both blank, unknown or not understood, \
                     so these people have no place on the axis.",
                );
                for row in &data.undated {
                    let is_selected = selected == Some(row.person);
                    ui.horizontal(|ui| {
                        let name = row_name(ui, row, is_selected);
                        if name.clicked() {
                            action = Some(TimelineAction::Jump(row.person));
                        }
                        #[cfg(test)]
                        {
                            panel.layout.undated.push((row.person, name.rect));
                            panel.layout.names.push((row.person, name.id));
                        }
                        ui.weak(format!(
                            "birth: {} · death: {}",
                            date_summary(&row.birth),
                            date_summary(&row.death)
                        ));
                    });
                }
            }
        });
    action
}

/// A person's name button: selected when they are the canvas selection, with
/// the row's tooltip on hover. It is a plain button, so Tab reaches it, the
/// arrow keys move between neighbouring names (egui's own focus navigation),
/// and Enter or Space selects the person.
fn row_name(ui: &mut egui::Ui, row: &TimelineRow, selected: bool) -> egui::Response {
    let resp = ui.add_sized(
        [TIMELINE_NAME_WIDTH, TIMELINE_ROW_HEIGHT],
        egui::Button::new(row.name.as_str()).selected(selected),
    );
    resp.on_hover_ui(|ui| row_tooltip(ui, row))
}

fn row_tooltip(ui: &mut egui::Ui, row: &TimelineRow) {
    for (i, line) in timeline_view::row_tooltip_lines(row).iter().enumerate() {
        if i == 0 {
            ui.strong(line.as_str());
        } else {
            ui.label(line.as_str());
        }
    }
}

/// The original text of a date, or a dash when blank.
fn date_summary(date: &lineage_core::DateAnalysis) -> String {
    let text = date.original.trim();
    if text.is_empty() {
        "—".to_owned()
    } else {
        text.to_owned()
    }
}

/// Paints one person's lifespan in its chart area: a solid line between known
/// birth and death years, a dashed stub towards the axis edge for a side with
/// no plottable year, a solid bar for the years certainly lived, hatched caps
/// for uncertain birth or death, a diamond for each of birth and death, and a
/// dot for each marriage with a range cap when the marriage date is uncertain.
fn paint_row(
    painter: &egui::Painter,
    rect: Rect,
    scale: &YearScale,
    axis: (i32, i32),
    row: &TimelineRow,
    ticks: &[i32],
    pal: &Palette,
) {
    let painter = painter.with_clip_rect(rect);
    let y = rect.center().y;
    let x = |year: f32| rect.left() + scale.x(year);
    let grid = Stroke::new(1.0, pal.connector.gamma_multiply(0.3));
    for &t in ticks {
        let gx = x(t as f32);
        painter.line_segment([pos2(gx, rect.top()), pos2(gx, rect.bottom())], grid);
    }

    let start = timeline_view::point_year(row.band.start.as_ref());
    let end = timeline_view::point_year(row.band.end.as_ref());
    let line = Stroke::new(1.5, pal.weak_text.gamma_multiply(0.8));
    match (start, end) {
        (Some(s), Some(e)) => {
            painter.line_segment([pos2(x(s), y), pos2(x(e), y)], line);
        }
        // A side with no plottable year is dashed out to the axis edge, so it
        // reads as unknown rather than as a known start or end.
        (Some(s), None) => dashed(&painter, pos2(x(s), y), pos2(x(axis.1 as f32), y), line),
        (None, Some(e)) => dashed(&painter, pos2(x(axis.0 as f32), y), pos2(x(e), y), line),
        (None, None) => dashed(
            &painter,
            pos2(x(axis.0 as f32), y),
            pos2(x(axis.1 as f32), y),
            line,
        ),
    }

    let bar = |from: f32, to: f32| {
        let (a, b) = (x(from.min(to)), x(from.max(to)).max(x(from.min(to)) + 2.0));
        Rect::from_min_max(
            pos2(a, y - TIMELINE_BAR_HEIGHT / 2.0),
            pos2(b, y + TIMELINE_BAR_HEIGHT / 2.0),
        )
    };
    if let Some((from, to)) = row.band.certain_years() {
        painter.rect_filled(bar(from as f32, to as f32), 2.0, pal.ribbon_accent);
    }
    for bound in [row.band.start.as_ref(), row.band.end.as_ref()]
        .into_iter()
        .flatten()
    {
        if let Some((from, to)) = timeline_view::uncertain_window(Some(bound), axis) {
            let r = bar(from, to);
            painter.rect_filled(r, 2.0, pal.ribbon_accent.gamma_multiply(0.18));
            hatch(&painter, r, pal.ribbon_accent);
        }
    }

    if let Some(year) = start {
        diamond(&painter, pos2(x(year), y), 5.0, pal.text, true);
    }
    if let Some(year) = end {
        diamond(&painter, pos2(x(year), y), 5.0, pal.text, false);
    }
    for m in &row.marriages {
        let marker_y = y - TIMELINE_BAR_HEIGHT;
        if let Some((from, to)) = timeline_view::uncertain_window(m.year.as_ref(), axis) {
            // An uncertain marriage gets a thin range cap, with end ticks, so
            // its uncertainty shows on the chart and not only in the tooltip.
            let cap = Stroke::new(1.0, pal.warning.gamma_multiply(0.7));
            painter.line_segment([pos2(x(from), marker_y), pos2(x(to), marker_y)], cap);
            for end in [from, to] {
                painter.line_segment(
                    [pos2(x(end), marker_y - 2.5), pos2(x(end), marker_y + 2.5)],
                    cap,
                );
            }
        }
        if let Some(year) = timeline_view::point_year(m.year.as_ref()) {
            painter.circle_filled(pos2(x(year), marker_y), 3.5, pal.warning);
        }
    }
}

/// A dashed horizontal line from `from` to `to`, for a side whose year is
/// not known.
fn dashed(painter: &egui::Painter, from: Pos2, to: Pos2, stroke: Stroke) {
    const DASH: f32 = 4.0;
    const GAP: f32 = 3.0;
    let len = (to.x - from.x).abs();
    let dir = if to.x >= from.x { 1.0 } else { -1.0 };
    let mut t = 0.0;
    while t < len {
        let end = (t + DASH).min(len);
        painter.line_segment(
            [
                pos2(from.x + dir * t, from.y),
                pos2(from.x + dir * end, from.y),
            ],
            stroke,
        );
        t += DASH + GAP;
    }
}

/// Diagonal hatching across `r` (painted clipped to `r`), marking uncertainty.
fn hatch(painter: &egui::Painter, r: Rect, color: Color32) {
    let stroke = Stroke::new(1.0, color.gamma_multiply(0.7));
    let h = r.height();
    let mut x = r.left() - h;
    while x < r.right() {
        painter.line_segment([pos2(x, r.bottom()), pos2(x + h, r.top())], stroke);
        x += 5.0;
    }
}

/// A diamond centred on `c`: filled for birth, outlined for death.
fn diamond(painter: &egui::Painter, c: Pos2, radius: f32, color: Color32, filled: bool) {
    let points = vec![
        pos2(c.x, c.y - radius),
        pos2(c.x + radius, c.y),
        pos2(c.x, c.y + radius),
        pos2(c.x - radius, c.y),
    ];
    let shape = if filled {
        egui::Shape::convex_polygon(points, color, Stroke::NONE)
    } else {
        egui::Shape::convex_polygon(points, Color32::TRANSPARENT, Stroke::new(1.5, color))
    };
    painter.add(shape);
}

/// The "Validate Tree" window.
#[derive(Debug, Clone)]
struct ValidationPanel {
    /// Which severities are listed, in [`Severity::ALL`] order.
    shown: [bool; 3],
    /// The report for the document revision it was computed at.
    report: Option<(u64, ValidationReport)>,
    /// Person links and expanders drawn in the last frame (tests only).
    #[cfg(test)]
    layout: ValidationLayout,
    /// Severity filter checkboxes drawn in the last frame (tests only).
    #[cfg(test)]
    filters: [Option<Rect>; 3],
}

impl Default for ValidationPanel {
    fn default() -> Self {
        ValidationPanel {
            shown: [true; 3],
            report: None,
            #[cfg(test)]
            layout: ValidationLayout::default(),
            #[cfg(test)]
            filters: [None; 3],
        }
    }
}

/// Where the "Validate Tree" window drew its person links and
/// "Show all N people" expanders.
#[derive(Debug, Clone, Default)]
struct ValidationLayout {
    links: Vec<(PersonId, Rect)>,
    expanders: Vec<Rect>,
}

/// "1 error", "3 warnings", "2 notes".
fn severity_count(severity: Severity, n: usize) -> String {
    let word = match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "note",
    };
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn severity_color(pal: &Palette, severity: Severity) -> Color32 {
    match severity {
        Severity::Error => pal.danger,
        Severity::Warning => pal.warning,
        Severity::Info => pal.ribbon_accent,
    }
}

/// State of the open "Find Duplicates" panel.
#[derive(Default)]
struct DuplicatesPanel {
    /// The latest scan request; only its reply is shown. While the scan
    /// thread ([`LineageApp::duplicate_worker`]) answers an older request,
    /// it has been cancelled and the latest request starts next.
    request: u64,
    /// The latest finished scan and the document revision it describes.
    result: Option<(u64, DuplicateScan)>,
    /// Why the latest scan could not run.
    error: Option<String>,
}

impl DuplicatesPanel {
    fn candidates(&self) -> &[DuplicateCandidate] {
        self.result
            .as_ref()
            .map_or(&[], |(_, scan)| scan.candidates.as_slice())
    }
}

/// A running background duplicate scan. Dropping it cancels the scan.
struct ScanWorker {
    request: u64,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<ScanReply>,
}

impl ScanWorker {
    fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for ScanWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The end of a background duplicate scan; `scan` is `None` if it was
/// cancelled.
struct ScanReply {
    request: u64,
    revision: u64,
    scan: Option<DuplicateScan>,
}

/// Whether a scanned pair is listed in the "Find Duplicates" panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairStatus {
    Visible,
    Dismissed,
    /// One of the two people no longer exists.
    Deleted,
}

/// State of the "Merge People" dialog.
struct MergeDialog {
    plan: MergePlan,
    /// Preview of `.1` computed at document revision `.0`.
    preview: Option<(u64, MergePlan, Result<MergePreview, MergeError>)>,
}

/// `focus` with its anchor moved from `from` to `to`.
fn refocus(focus: BranchFocus, from: PersonId, to: PersonId) -> BranchFocus {
    let swap = |id: PersonId| if id == from { to } else { id };
    match focus {
        BranchFocus::All => BranchFocus::All,
        BranchFocus::Ancestors(id) => BranchFocus::Ancestors(swap(id)),
        BranchFocus::Descendants(id) => BranchFocus::Descendants(swap(id)),
        BranchFocus::Lineage(id) => BranchFocus::Lineage(swap(id)),
    }
}

/// Shortens `text` to one line of at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

/// A button pressed in the "Find Duplicates" panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DuplicateAction {
    Jump(PersonId),
    Merge(PersonId, PersonId),
    Dismiss((PersonId, PersonId)),
    Refresh,
    Restore,
}

/// People listed under a relationship picker's filter.
const PICKER_LIMIT: usize = 8;

/// (document revision, person A, person B) a relationship result describes.
type RelationshipKey = (u64, PersonId, PersonId);

/// State of the open "Find Relationship" window.
#[derive(Debug, Default)]
struct RelationshipPanel {
    a: Option<PersonId>,
    b: Option<PersonId>,
    query_a: String,
    query_b: String,
    /// Index of the path shown and highlighted.
    active: usize,
    /// The result for the current people and revision; recomputed by
    /// [`LineageApp::refresh_relationship`] whenever either changes.
    result: Option<(RelationshipKey, Result<RelationshipSummary, TreeError>)>,
}

/// Which of the two people a picker chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum RelationshipSlot {
    A,
    B,
}

impl RelationshipSlot {
    fn title(self) -> &'static str {
        match self {
            RelationshipSlot::A => "Person A:",
            RelationshipSlot::B => "Person B:",
        }
    }
}

/// A button pressed in the "Find Relationship" window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelationshipAction {
    Set(RelationshipSlot, PersonId),
    Swap,
    Choose(usize),
    Jump(PersonId),
    FitPath,
    Clear,
}

/// Rulers, everyone on a succession path, and its parent → child links.
#[derive(Debug, Default)]
struct SuccessionHighlight {
    rulers: BTreeSet<PersonId>,
    people: BTreeSet<PersonId>,
    parent_child: BTreeSet<(PersonId, PersonId)>,
}

/// What the canvas highlights for the active relationship path.
#[derive(Debug, Default, PartialEq, Eq)]
struct PathHighlight {
    people: BTreeSet<PersonId>,
    /// (parent, child)
    parent_child: BTreeSet<(PersonId, PersonId)>,
    /// Lower id first.
    partners: BTreeSet<(PersonId, PersonId)>,
}

/// World bounding box of everything junction `j` can draw: its parents'
/// and children's cards (highlight segments start and end there), its
/// drops and its bus. `None` if it touches nothing laid out.
fn junction_bounds(layout: &TreeLayout, j: &lineage_core::Junction) -> Option<lineage_core::Rect> {
    let cards = j
        .parents
        .iter()
        .chain(&j.children)
        .filter_map(|id| layout.rect(*id));
    let points = j
        .drops
        .iter()
        .map(|&(x, y)| lineage_core::Rect::new(x, y, 0.0, 0.0))
        .chain(
            j.drops
                .first()
                .map(|&(x, _)| lineage_core::Rect::new(x, j.bus_y, 0.0, 0.0)),
        );
    cards.chain(points).reduce(|a, b| a.union(&b))
}

/// World-space segments highlighting the parent → child links of `edges`
/// that run through junction `j`: from each such parent to its drop (for a
/// partnered couple on one row, along the partner connector from the
/// parent's card to the shared midpoint drop), down to the bus, along it,
/// and down into the child.
fn path_junction_segments(
    layout: &TreeLayout,
    j: &lineage_core::Junction,
    edges: &BTreeSet<(PersonId, PersonId)>,
) -> Vec<[(f32, f32); 2]> {
    let mut out = Vec::new();
    let shared_drop = j.drops.len() != j.parents.len();
    for (pi, parent) in j.parents.iter().enumerate() {
        let children: Vec<lineage_core::Rect> = j
            .children
            .iter()
            .filter(|c| edges.contains(&(*parent, **c)))
            .filter_map(|c| layout.rect(*c))
            .collect();
        if children.is_empty() {
            continue;
        }
        let drop = if shared_drop {
            j.drops.first()
        } else {
            j.drops.get(pi)
        };
        let Some(&drop) = drop else {
            continue;
        };
        if shared_drop {
            if let Some(r) = layout.rect(*parent) {
                let edge = if r.center().0 <= drop.0 {
                    r.right()
                } else {
                    r.x
                };
                out.push([(edge, drop.1), drop]);
            }
        }
        for child in children {
            let cx = child.center().0;
            out.push([drop, (drop.0, j.bus_y)]);
            out.push([(drop.0, j.bus_y), (cx, j.bus_y)]);
            out.push([(cx, j.bus_y), (cx, child.y)]);
        }
    }
    out
}

/// "#3 John Smith (1900 – 1970) · Leeds" for a duplicate candidate.
fn duplicate_person_label(p: &lineage_core::Person) -> String {
    let mut label = format!("{} {}", p.id, p.display_name());
    let span = p.lifespan();
    if !span.is_empty() {
        label.push_str(&format!(" ({span})"));
    }
    let place = p.data.birth_place.trim();
    if !place.is_empty() {
        label.push_str(&format!(" · {place}"));
    }
    label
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

/// Empties the egui text-undo stacks of every inspector field, including
/// the marriage fields shown for each of `partners`.
fn clear_text_undo(ctx: &egui::Context, partners: &[PersonId]) {
    let marriage = partners
        .iter()
        .flat_map(|&p| [TextField::MarriageDate(p), TextField::MarriagePlace(p)]);
    for field in TextField::PERSON.into_iter().chain(marriage) {
        let wid = field.widget_id();
        if let Some(mut state) = egui::TextEdit::load_state(ctx, wid) {
            state.clear_undoer();
            state.store(ctx, wid);
        }
    }
}

/// Full, uncapped text of the warnings panel.
fn warnings_text(import: &[String], export: &[String]) -> String {
    let mut out = String::new();
    for (title, items) in [("Import warnings", import), ("Export notes", export)] {
        if items.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{title} ({}):\n", items.len()));
        for w in items {
            out.push_str(&format!("• {w}\n"));
        }
    }
    out
}

/// The person keyboard navigation moves to from `from`. Tab order is
/// reading order (row by row, left to right, wrapping); arrows move along
/// a row, or up/down to the nearest parent/child (else the nearest person
/// in the adjacent row). With nothing selected, any key picks the first
/// person in reading order.
fn navigate(
    doc: &TreeDocument,
    layout: &TreeLayout,
    from: Option<PersonId>,
    nav: Nav,
) -> Option<PersonId> {
    let mut order: Vec<(PersonId, lineage_core::Rect)> =
        layout.nodes.iter().map(|(id, n)| (*id, n.rect)).collect();
    order.sort_by(|a, b| a.1.y.total_cmp(&b.1.y).then(a.1.x.total_cmp(&b.1.x)));
    let Some((cur, cur_rect)) = from.and_then(|id| layout.rect(id).map(|r| (id, r))) else {
        return order.first().map(|(id, _)| *id);
    };
    let idx = order.iter().position(|(id, _)| *id == cur)?;
    let n = order.len();
    let cx = cur_rect.center().0;
    let nearest = |cands: &mut dyn Iterator<Item = (PersonId, lineage_core::Rect)>| {
        cands
            .min_by(|a, b| {
                (a.1.center().0 - cx)
                    .abs()
                    .total_cmp(&(b.1.center().0 - cx).abs())
                    .then(a.0.cmp(&b.0))
            })
            .map(|(id, _)| id)
    };
    let row = |pick: &dyn Fn(f32) -> bool| -> Option<PersonId> {
        // The adjacent row in the chosen direction.
        let y = order
            .iter()
            .map(|(_, r)| r.y)
            .filter(|y| pick(*y))
            .min_by(|a, b| (a - cur_rect.y).abs().total_cmp(&(b - cur_rect.y).abs()))?;
        nearest(&mut order.iter().copied().filter(|(_, r)| r.y == y))
    };
    let relatives = |ids: Vec<PersonId>| -> Option<PersonId> {
        nearest(
            &mut ids
                .into_iter()
                .filter_map(|id| layout.rect(id).map(|r| (id, r))),
        )
    };
    match nav {
        Nav::Next => Some(order[(idx + 1) % n].0),
        Nav::Prev => Some(order[(idx + n - 1) % n].0),
        Nav::Left => order[..idx]
            .iter()
            .rev()
            .find(|(_, r)| r.y == cur_rect.y)
            .map(|(id, _)| *id),
        Nav::Right => order[idx + 1..]
            .iter()
            .find(|(_, r)| r.y == cur_rect.y)
            .map(|(id, _)| *id),
        Nav::Up => relatives(doc.parents_of(cur)).or_else(|| row(&|y| y < cur_rect.y)),
        Nav::Down => relatives(doc.children_of(cur)).or_else(|| row(&|y| y > cur_rect.y)),
    }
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

/// `path` with `format`'s extension appended when it has none.
fn with_export_extension(path: &Path, format: ExportFormat) -> PathBuf {
    let mut p = path.to_path_buf();
    if p.extension().is_none() {
        p.set_extension(format.extension());
    }
    p
}

/// Card text for `person` on a card `card_w` world units wide, fitted
/// with the width egui lays the text out at zoom `z`.
fn card_text(
    ctx: &egui::Context,
    person: &lineage_core::Person,
    card_w: f32,
    z: f32,
    features: CardFeatures,
) -> CardText {
    CardText::with_features(
        person,
        card_w,
        &mut |t, size| drawn_width(ctx, t, size, z) / z,
        features,
    )
}

/// On-screen width in pixels of `text` at world font `size` and zoom `z`.
fn drawn_width(ctx: &egui::Context, text: &str, size: f32, z: f32) -> f32 {
    let font = FontId::proportional((size * z).max(1.0));
    ctx.fonts_mut(|f| {
        f.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
            .size()
            .x
    })
}

fn display_file(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn portrait_input(dir: &Path) -> PathBuf {
        let path = dir.join("input.png");
        std::fs::write(&path, crate::icon::PNG).unwrap();
        path
    }

    #[test]
    fn portrait_attach_replace_clear_and_save_as_preserve_history() {
        let (mut app, id) = app_with_person();
        let dir = tempfile::tempdir().unwrap();
        let input = portrait_input(dir.path());
        let first = dir.path().join("First.lineage");
        let second = dir.path().join("Second.lineage");
        let reference = |app: &LineageApp| app.doc.person(id).unwrap().portrait.clone();
        app.attach_portrait(id, &input);
        let pending = reference(&app).unwrap();
        assert!(app.portrait_store.thumbnail(&pending).is_some());
        app.undo();
        assert!(reference(&app).is_none());
        app.redo();
        assert_eq!(reference(&app).as_deref(), Some(pending.as_str()));
        assert!(app.save_to(&first));
        let old = reference(&app).unwrap();
        app.attach_portrait(id, &input);
        assert_ne!(reference(&app).as_deref(), Some(old.as_str()));
        app.clear_portrait(id);
        assert!(reference(&app).is_none());
        app.undo();
        assert!(reference(&app).is_some());
        // Redo has no portrait, while the older undo state still refers to First.
        assert!(app.save_to(&second));
        let relocated = reference(&app).unwrap();
        assert!(relocated.starts_with("Second.portraits/"));
        assert!(!app.is_modified());
        assert!(app.portrait_store.thumbnail(&relocated).is_some());
        app.redo();
        assert!(reference(&app).is_none());
        assert!(app.is_modified());
        app.undo();
        assert_eq!(reference(&app).unwrap(), relocated);
        assert!(!app.is_modified());
        app.undo();
        assert_eq!(reference(&app).unwrap(), old);
        assert!(app.portrait_store.thumbnail(&old).is_some());
        assert!(app.save_to(&second));
        assert!(reference(&app).unwrap().starts_with("Second.portraits/"));
        assert_eq!(lineage_core::load(&second).unwrap(), app.doc);
    }

    #[test]
    fn staged_portraits_survive_undo_and_redo_but_drop_when_history_loses_them() {
        let (mut app, id) = app_with_person();
        app.history = History::new(2);
        let dir = tempfile::tempdir().unwrap();
        let input = portrait_input(dir.path());
        let ctx = egui::Context::default();
        let reference = |app: &LineageApp| app.doc.person(id).unwrap().portrait.clone().unwrap();

        app.attach_portrait(id, &input);
        let first = reference(&app);
        app.clear_portrait(id);
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            app.portrait_store.thumbnail(&first).is_some(),
            "undo keeps cleared assets"
        );
        app.attach_portrait(id, &input);
        let second = reference(&app);
        app.attach_portrait(id, &input);
        let third = reference(&app);
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            app.portrait_store.thumbnail(&first).is_none(),
            "evicted undo releases the image"
        );
        assert!(app
            .thumbnails
            .get(&ctx, &app.portrait_store, &third)
            .is_some());

        app.undo();
        assert_eq!(reference(&app), second);
        app.begin_text_edit(id, TextField::Name);
        app.end_text_edit();
        assert!(app.history.can_redo(), "a no-op text edit restores redo");
        assert!(app.portrait_store.thumbnail(&third).is_some());
        app.attach_portrait(id, &input);
        run_frame(&mut app, &ctx, vec![]);
        assert!(!app.history.can_redo());
        assert!(
            app.portrait_store.thumbnail(&third).is_none(),
            "divergent edit releases redo assets"
        );
        assert!(
            app.thumbnails
                .get(&ctx, &app.portrait_store, &third)
                .is_none(),
            "orphaned texture also released"
        );
        assert!(app.portrait_store.thumbnail(&second).is_some());
    }

    fn outlined_slot(
        output: &egui::FullOutput,
        matches: impl Fn(Rect) -> bool,
    ) -> Option<&egui::epaint::RectShape> {
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(frame) if frame.stroke.width > 0.0 && matches(frame.rect) => {
                    Some(frame)
                }
                _ => None,
            })
    }

    fn inspector_portrait_frame(app: &mut LineageApp, id: PersonId) -> egui::FullOutput {
        let ctx = egui::Context::default();
        app.theme.apply(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            app.inspector_portrait(ui, id);
        });
        out.textures_delta.clear();
        out
    }

    #[test]
    fn inspector_portrait_placeholders_distinguish_each_sex_in_both_themes() {
        use lineage_core::Sex;

        let (mut app, id) = app_with_person();
        let mut light_accents = Vec::new();
        for theme in [Theme::Light, Theme::Dark] {
            app.set_theme(theme);
            let mut accents = Vec::new();
            let mut glyphs = Vec::new();
            for sex in [
                Sex::Female,
                Sex::Male,
                Sex::Other,
                Sex::Unknown,
                Sex::Unspecified,
            ] {
                app.doc.person_data_mut(id).unwrap().sex = sex;
                let output = inspector_portrait_frame(&mut app, id);
                let frame = outlined_slot(&output, |rect| rect.size() == vec2(56.0, 56.0))
                    .unwrap_or_else(|| panic!("{theme:?}/{sex:?}: no preview frame"));
                let glyph: Vec<_> = output
                    .shapes
                    .iter()
                    .map(|s| s.shape.visual_bounding_rect())
                    .filter(|bounds| {
                        bounds.is_positive() && frame.rect.shrink(2.0).contains_rect(*bounds)
                    })
                    .map(|bounds| bounds.translate(-frame.rect.min.to_vec2()))
                    .collect();
                assert!(!glyph.is_empty(), "{theme:?}/{sex:?}: no vector glyph");
                if sex == Sex::Unspecified {
                    assert_eq!(accents.last(), Some(&frame.stroke.color));
                    assert_eq!(glyphs.last(), Some(&glyph));
                } else {
                    assert!(
                        !accents.contains(&frame.stroke.color),
                        "{theme:?}/{sex:?}: reused accent"
                    );
                    assert!(
                        !glyphs.contains(&glyph),
                        "{theme:?}/{sex:?}: reused geometry"
                    );
                    accents.push(frame.stroke.color);
                    glyphs.push(glyph);
                }
            }
            if theme == Theme::Light {
                light_accents = accents;
            } else {
                assert!(accents
                    .iter()
                    .zip(&light_accents)
                    .all(|(dark, light)| dark != light));
            }
        }
    }

    #[test]
    fn inspector_portrait_warning_remains_distinct_from_the_placeholder() {
        let (mut app, id) = app_with_person();
        let missing_warning = |output: &egui::FullOutput| {
            output.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::Text(text) if
                    text.galley.job.text == "Portrait missing or unreadable")
            })
        };
        let preview = |rect: Rect| rect.size() == vec2(56.0, 56.0);

        let unattached = inspector_portrait_frame(&mut app, id);
        assert!(outlined_slot(&unattached, preview).is_some());
        assert!(!missing_warning(&unattached));

        app.doc
            .set_portrait(id, Some("Family.portraits/missing.png".into()))
            .unwrap();
        let missing = inspector_portrait_frame(&mut app, id);
        assert!(missing_warning(&missing));
        assert!(outlined_slot(&missing, preview).is_none());
    }

    #[test]
    fn card_portrait_placeholder_respects_visibility_and_text_insets() {
        let (mut app, id) = app_with_person();
        app.set_module_enabled(dynasty::ID, true);
        let data = app.doc.person_data_mut(id).unwrap();
        data.name = "Catherine Alexandra Mary Anne Charlotte de Normandy".into();
        data.birth = "15 February 1800".into();
        data.death = "27 November 1900".into();
        data.title = "Queen".into();
        data.house = "Normandy".into();
        data.is_ruler = true;
        data.sex = lineage_core::Sex::Other;
        app.set_home_person(Some(id));
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);

        for reference in [None, Some("Family.portraits/missing.png".into())] {
            app.doc.set_portrait(id, reference).unwrap();
            for show in [true, false] {
                app.set_show_portraits(show);
                let output = run_frame(&mut app, &ctx, vec![]);
                let cl = &app.canvas_layout;
                let zoom = app.camera.zoom;
                let card = app
                    .camera
                    .rect_to_screen(cl.canvas.unwrap(), app.layout.rect(id).unwrap());
                let (slot, _) = card_regions(card, zoom);
                let frame = outlined_slot(&output, |rect| rect == slot);
                assert_eq!(frame.is_some(), show, "placeholder frame visibility");
                assert!(cl.portraits.is_empty(), "no real thumbnail is available");
                if show {
                    assert!(
                        output.shapes.iter().any(|clipped| {
                            let bounds = clipped.shape.visual_bounding_rect();
                            bounds.is_positive() && slot.shrink(2.0).contains_rect(bounds)
                        }),
                        "placeholder glyph is painted"
                    );
                    assert_card_portrait_clearance(&app, id, slot);
                } else {
                    assert!(cl.portrait_card_text.is_empty(), "no portrait text inset");
                }
            }
        }
    }

    fn assert_card_portrait_clearance(app: &LineageApp, id: PersonId, slot: Rect) {
        let cl = &app.canvas_layout;
        let z = app.camera.zoom;
        let card = app
            .camera
            .rect_to_screen(cl.canvas.unwrap(), app.layout.rect(id).unwrap());
        assert!(card.contains_rect(slot));
        assert_eq!(cl.house_bars.len(), 1);
        assert!(!slot.intersects(cl.house_bars[0].1));
        let star = card.min + vec2(card::HOME_STAR_CENTRE.0, card::HOME_STAR_CENTRE.1) * z;
        let star_rect =
            Rect::from_center_size(star, egui::Vec2::splat(2.0 * card::HOME_STAR_RADIUS * z));
        assert_eq!(cl.home_stars, vec![id]);
        assert!(!slot.intersects(star_rect));
        assert_eq!(cl.crowns.len(), 1);
        assert!(!slot.intersects(cl.crowns[0].1));
        assert!(!slot.intersects(cl.subtitles[0].2));
        assert_eq!(cl.portrait_card_text.len(), 3, "name and two date lines");
        for (_, text) in &cl.portrait_card_text {
            assert!(card.contains_rect(*text));
            assert!(!slot.intersects(*text));
            assert!(!star_rect.intersects(*text));
            assert!(!cl.crowns[0].1.intersects(*text));
        }
    }

    #[test]
    fn visible_portrait_keeps_card_text_and_badges_clear_and_uses_cached_texture() {
        let (mut app, id) = app_with_person();
        app.set_module_enabled(dynasty::ID, true);
        let dir = tempfile::tempdir().unwrap();
        let photo = portrait_input(dir.path());
        let data = app.doc.person_data_mut(id).unwrap();
        data.name = "Catherine Alexandra Mary Anne Charlotte de Normandy".into();
        data.birth = "15 February 1800".into();
        data.death = "27 November 1900".into();
        data.title = "Queen".into();
        data.house = "Normandy".into();
        data.is_ruler = true;
        app.set_home_person(Some(id));
        app.attach_portrait(id, &photo);
        let tree = dir.path().join("Family.lineage");
        assert!(app.save_to(&tree));
        let reference = app.doc.person(id).unwrap().portrait.clone().unwrap();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let cl = &app.canvas_layout;
        let [(drawn, photo)] = cl.portraits.as_slice() else {
            panic!("one portrait expected")
        };
        assert_eq!(*drawn, id);
        assert_card_portrait_clearance(&app, id, *photo);
        let texture = app
            .thumbnails
            .get(&ctx, &app.portrait_store, &reference)
            .unwrap();
        std::fs::remove_file(dir.path().join(&reference)).unwrap();
        app.request_zoom(1.25);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            app.thumbnails.get(&ctx, &app.portrait_store, &reference),
            Some(texture)
        );
        assert_eq!(app.canvas_layout.portraits.len(), 1);
        let undo_steps = app.history.undo_len();
        dispatch_frame(&mut app, &ctx, MenuAction::TogglePortraits);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.canvas_layout.portraits.is_empty());
        assert_eq!(app.history.undo_len(), undo_steps);
        assert!(!app.is_modified());
        // Reopening clears textures; the missing file falls back to a placeholder.
        app.open_path(&tree);
        app.selected = Some(id);
        app.set_show_portraits(true);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.canvas_layout.portraits.is_empty());
        assert!(app
            .portrait_controls
            .iter()
            .any(|(label, _, _)| *label == "Re-link Portrait…"));
    }

    #[test]
    fn portrait_view_setting_can_be_clicked_at_minimum_window_size() {
        let (mut app, _) = app_with_person();
        let ctx = egui::Context::default();
        narrow_frame(&mut app, &ctx, vec![]);
        let view = app
            .ribbon_layout
            .tabs
            .iter()
            .find(|(tab, _)| *tab == RibbonTab::View)
            .unwrap()
            .1;
        narrow_click(&mut app, &ctx, view.center());
        let settings = scroll_ribbon_to(&mut app, &ctx, "Settings…");
        narrow_click(&mut app, &ctx, settings.center());
        let checkbox = app
            .ribbon_layout
            .portraits_setting
            .expect("portrait setting shown");
        assert!(Rect::from_min_size(Pos2::ZERO, NARROW).contains_rect(checkbox));
        assert!(app.show_portraits);
        narrow_click(&mut app, &ctx, checkbox.center());
        assert!(!app.show_portraits);
    }

    #[test]
    fn portrait_controls_fit_and_clear_click_works_at_minimum_window_size() {
        let (mut app, id) = app_with_person();
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let photo = portrait_input(dir.path());
        let path = dir.path().join("Family.lineage");
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        let controls = |app: &LineageApp| {
            for (label, button, clip) in &app.portrait_controls {
                assert!(
                    window.contains_rect(*button) && clip.contains_rect(*button),
                    "{label} clipped: {button:?}"
                );
            }
            app.portrait_controls
                .iter()
                .map(|(label, _, _)| *label)
                .collect::<Vec<_>>()
        };
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(controls(&app), ["Attach Portrait…"]);
        app.attach_portrait(id, &photo);
        assert!(app.save_to(&path));
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(controls(&app), ["Attach Portrait…", "Clear Portrait"]);
        let reference = app.doc.person(id).unwrap().portrait.as_ref().unwrap();
        std::fs::remove_file(dir.path().join(reference)).unwrap();
        app.open_path(&path);
        app.selected = Some(id);
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(controls(&app), ["Re-link Portrait…", "Clear Portrait"]);
        let clear = app.portrait_controls[1].1.center();
        narrow_click(&mut app, &ctx, clear);
        assert!(app.doc.person(id).unwrap().portrait.is_none());
        app.undo();
        // Re-link does not retain the missing reference or cached failure.
        app.attach_portrait(id, &photo);
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(controls(&app), ["Attach Portrait…", "Clear Portrait"]);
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

    #[test]
    fn canvas_cards_show_full_dates_within_the_card() {
        let w23 = "W".repeat(23);
        let people = [
            ("Eleanor", "February 15, 1944", "April 26, 2020"),
            ("Theodore", "September 28, 1939", "September 28, 2020"),
            ("Short", "1944", "2020"),
            (&w23, &w23, &w23),
            (
                "山田太郎山田太郎山田太郎山田太郎",
                "一九四四年二月十五日",
                "二〇二〇年四月二十六日",
            ),
            (&"龍".repeat(40), &"W".repeat(60), ""),
        ];
        let mut d = TreeDocument::new();
        let ids: Vec<_> = people
            .iter()
            .map(|(name, birth, death)| {
                d.add_person(PersonData {
                    name: name.to_string(),
                    birth: birth.to_string(),
                    death: death.to_string(),
                    ..PersonData::default()
                })
                .unwrap()
            })
            .collect();
        let layout = TreeLayoutEngine::default().layout(&d);
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        for z in [0.25_f32, 0.5, 1.0, 2.0, 4.0] {
            let texts: Vec<CardText> = ids
                .iter()
                .map(|&id| {
                    let r = layout.rect(id).unwrap();
                    let text = card_text(&ctx, d.person(id).unwrap(), r.w, z, CardFeatures::ALL);
                    // Everything drawn fits the card's padded width on screen.
                    let room = card::text_room(r.w) * z;
                    let lines = [(&text.name, card::NAME_SIZE)]
                        .into_iter()
                        .chain(text.subtitle.iter().map(|l| (l, card::SUBTITLE_SIZE)))
                        .chain(text.dates.iter().map(|l| (l, card::DATE_SIZE)));
                    for (line, size) in lines {
                        let w = drawn_width(&ctx, line, size, z);
                        assert!(w <= room + 0.01, "z {z}: {line:?} is {w}px, room {room}px");
                    }
                    text
                })
                .collect();
            let dates = |i: usize| texts[i].dates.clone();
            assert_eq!(
                dates(0),
                ["b. February 15, 1944", "d. April 26, 2020"],
                "z {z}"
            );
            assert_eq!(dates(1), ["b. September 28, 1939", "d. September 28, 2020"]);
            assert_eq!(dates(2), ["1944 – 2020"]);
            // Wide text is cut by drawn width, not by character count.
            assert!(texts[3].name.ends_with('…') && !texts[3].name.contains(&w23));
            assert!(texts[3].dates.iter().all(|l| l.ends_with('…')));
            assert!(texts[5].name.ends_with('…'));
            assert!(texts[5].dates[0].ends_with('…'));
        }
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
                TextField::BirthPlace => data.birth_place.push(ch),
                TextField::Death => data.death.push(ch),
                TextField::DeathPlace => data.death_place.push(ch),
                TextField::Notes => data.notes.push(ch),
                TextField::House => data.house.push(ch),
                TextField::Title => data.title.push(ch),
                TextField::NamePart(part) => {
                    let mut text = data.structured_name().get(part).to_owned();
                    text.push(ch);
                    data.set_name_part(part, text);
                }
                TextField::MarriageDate(_) | TextField::MarriagePlace(_) => {
                    unreachable!("use type_marriage")
                }
            }
            app.edit_text(id, field, data);
        }
    }

    fn type_marriage(app: &mut LineageApp, id: PersonId, field: TextField, text: &str) {
        for ch in text.chars() {
            let (partner, place) = match field {
                TextField::MarriageDate(p) => (p, false),
                TextField::MarriagePlace(p) => (p, true),
                _ => unreachable!("use type_into"),
            };
            let mut data = app.doc.marriage(id, partner).unwrap().clone();
            if place {
                data.place.push(ch);
            } else {
                data.date.push(ch);
            }
            app.edit_marriage(id, partner, field, data);
        }
    }

    #[test]
    fn place_fields_coalesce_and_undo_like_other_fields() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::BirthPlace, "Leeds");
        assert_eq!(app.history.undo_len(), start + 1, "one step per session");
        type_into(&mut app, a, TextField::DeathPlace, "York");
        assert_eq!(app.history.undo_len(), start + 2, "new field, new step");
        app.end_text_edit();
        let p = &app.doc.person(a).unwrap().data;
        assert_eq!(
            (p.birth_place.as_str(), p.death_place.as_str()),
            ("Leeds", "York")
        );
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.death_place, "");
        assert_eq!(app.doc.person(a).unwrap().data.birth_place, "Leeds");
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.birth_place, "");
        app.redo();
        app.redo();
        assert_eq!(app.doc.person(a).unwrap().data.death_place, "York");
        // Cards still show only the name and dates.
        let text = CardText::new(app.doc.person(a).unwrap(), 400.0, &mut |t, size| {
            t.chars().count() as f32 * size
        });
        assert!(!format!("{text:?}").contains("York"), "{text:?}");
    }

    #[test]
    fn marriage_fields_coalesce_and_undo_redo() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        let start = app.history.undo_len();
        type_marriage(&mut app, a, TextField::MarriageDate(b), "1900");
        assert_eq!(app.history.undo_len(), start + 1);
        type_marriage(&mut app, a, TextField::MarriagePlace(b), "Ely");
        assert_eq!(app.history.undo_len(), start + 2);
        app.end_text_edit();
        assert_eq!(
            app.doc.marriage(b, a),
            Some(&MarriageData {
                date: "1900".into(),
                place: "Ely".into()
            })
        );
        app.undo();
        assert_eq!(app.doc.marriage(a, b).unwrap().place, "");
        assert_eq!(app.doc.marriage(a, b).unwrap().date, "1900");
        app.undo();
        assert_eq!(app.doc.marriage(a, b), Some(&MarriageData::default()));
        app.redo();
        app.redo();
        assert_eq!(app.doc.marriage(a, b).unwrap().place, "Ely");

        // A no-op session leaves no step; unlinking removes the details and
        // undoing the unlink brings them back.
        let steps = app.history.undo_len();
        type_marriage(&mut app, a, TextField::MarriagePlace(b), "x");
        let mut m = app.doc.marriage(a, b).unwrap().clone();
        m.place.pop();
        app.edit_marriage(a, b, TextField::MarriagePlace(b), m);
        app.end_text_edit();
        assert_eq!(app.history.undo_len(), steps);
        app.unlink(a, b, LinkKind::Partner);
        assert_eq!(app.doc.marriage(a, b), None);
        app.undo();
        assert_eq!(app.doc.marriage(a, b).unwrap().place, "Ely");
    }

    #[test]
    fn inspector_shows_place_and_marriage_fields() {
        let ctx = egui::Context::default();
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        app.selected = Some(a);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| app.inspector(ui));
        out.textures_delta.clear();
        for field in [
            TextField::BirthPlace,
            TextField::DeathPlace,
            TextField::MarriageDate(b),
            TextField::MarriagePlace(b),
        ] {
            assert!(
                egui::TextEdit::load_state(&ctx, field.widget_id()).is_some(),
                "{field:?} is shown"
            );
        }
    }

    fn name_part(app: &LineageApp, id: PersonId, part: NamePart) -> String {
        app.doc
            .person(id)
            .unwrap()
            .data
            .structured_name()
            .get(part)
            .to_owned()
    }

    #[test]
    fn name_part_typing_coalesces_and_rebuilds_the_name() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        let data = |app: &LineageApp| app.doc.person(a).unwrap().data.clone();
        assert!(!data(&app).has_name_override());
        assert_eq!(name_part(&app, a, NamePart::Given), "New");
        assert_eq!(name_part(&app, a, NamePart::Surname), "person");

        type_into(&mut app, a, TextField::NamePart(NamePart::Prefix), "Dr.");
        assert_eq!(app.history.undo_len(), start + 1, "one step per session");
        assert_eq!(data(&app).name, "Dr. New person");
        assert!(data(&app).has_name_override());
        type_into(&mut app, a, TextField::NamePart(NamePart::Suffix), "Jr.");
        assert_eq!(app.history.undo_len(), start + 2, "new part, new step");
        assert_eq!(data(&app).name, "Dr. New person Jr.");
        // Plain name typing after a part is its own step too.
        type_into(&mut app, a, TextField::Name, "!");
        assert_eq!(app.history.undo_len(), start + 3);
        assert!(!data(&app).name_parts_match_name());
        app.end_text_edit();

        app.undo();
        assert_eq!(data(&app).name, "Dr. New person Jr.");
        app.undo();
        assert_eq!(data(&app).name, "Dr. New person");
        assert_eq!(name_part(&app, a, NamePart::Suffix), "");
        app.undo();
        assert_eq!(data(&app).name, "New person");
        assert!(!data(&app).has_name_override(), "override undone too");
        assert_eq!(app.history.undo_len(), start);
        app.redo();
        app.redo();
        assert_eq!(data(&app).name, "Dr. New person Jr.");
        assert_eq!(data(&app).name_parts.suffix, "Jr.");
    }

    #[test]
    fn noop_name_part_session_is_dropped() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        let data = app.doc.person(a).unwrap().data.clone();
        app.edit_text(a, TextField::NamePart(NamePart::Given), data.clone());
        app.end_text_edit();
        assert_eq!(app.history.undo_len(), start);
        assert_eq!(app.doc.person(a).unwrap().data, data, "no override appears");
    }

    #[test]
    fn name_part_buttons_are_single_undo_steps() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::NamePart(NamePart::Surname), "s");
        type_into(&mut app, a, TextField::Name, " x");
        app.end_text_edit();
        let data = |app: &LineageApp| app.doc.person(a).unwrap().data.clone();
        assert_eq!(data(&app).name, "New persons x");
        assert_eq!(data(&app).name_parts.surname, "persons");
        let steps = app.history.undo_len();

        app.apply_name_action(a, NameAction::NameFromParts);
        assert_eq!(app.history.undo_len(), steps + 1);
        assert_eq!(data(&app).name, "New persons");
        assert!(data(&app).name_parts_match_name());

        app.apply_name_action(a, NameAction::ResetParts);
        assert_eq!(app.history.undo_len(), steps + 2);
        assert!(!data(&app).has_name_override());
        assert_eq!(data(&app).name, "New persons", "name is kept");

        app.undo();
        assert!(data(&app).has_name_override());
        app.undo();
        assert_eq!(data(&app).name, "New persons x");
        app.redo();
        app.redo();
        assert!(!data(&app).has_name_override());
    }

    #[test]
    fn name_parts_section_is_collapsed_until_opened() {
        let ctx = egui::Context::default();
        let (mut app, _) = app_with_person();
        let given = TextField::NamePart(NamePart::Given).widget_id();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| app.inspector(ui));
        out.textures_delta.clear();
        assert!(
            egui::TextEdit::load_state(&ctx, given).is_none(),
            "collapsed"
        );
        app.name_parts_open = true;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| app.inspector(ui));
        out.textures_delta.clear();
        for part in NamePart::ALL {
            assert!(
                egui::TextEdit::load_state(&ctx, TextField::NamePart(part).widget_id()).is_some(),
                "{part:?} is shown"
            );
        }
    }

    #[test]
    fn typing_in_a_name_part_through_the_ui() {
        let ctx = egui::Context::default();
        let (mut app, a) = app_with_person();
        app.name_parts_open = true;
        let start = app.history.undo_len();
        let field = TextField::NamePart(NamePart::SurnamePrefix);
        run_frame(&mut app, &ctx, vec![]);
        ctx.memory_mut(|m| m.request_focus(field.widget_id()));
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![egui::Event::Text("van".into())]);
        run_frame(&mut app, &ctx, vec![egui::Event::Text(" der".into())]);
        let data = app.doc.person(a).unwrap().data.clone();
        assert_eq!(data.name, "New van der person");
        assert_eq!(data.name_parts.surname_prefix, "van der");
        assert_eq!(app.history.undo_len(), start + 1, "one typing session");
        app.undo();
        assert_eq!(
            app.doc.person(a).unwrap().data,
            PersonData::named("New person")
        );
    }

    #[test]
    fn text_undo_reset_covers_name_part_fields() {
        let ctx = egui::Context::default();
        let wid = TextField::NamePart(NamePart::Surname).widget_id();
        let mut state = egui::text_edit::TextEditState::default();
        let mut undoer = state.undoer();
        undoer.add_undo(&(Default::default(), "stale".to_string()));
        state.set_undoer(undoer);
        state.store(&ctx, wid);
        clear_text_undo(&ctx, &[]);
        assert!(!egui::TextEdit::load_state(&ctx, wid)
            .unwrap()
            .undoer()
            .has_undo(&(Default::default(), "now".to_string())));
    }

    #[test]
    fn editing_a_partial_imported_name_part_keeps_the_name() {
        let dir = tempfile_dir("partial-names");
        let path = dir.join("partial.ged");
        std::fs::write(
            &path,
            "0 HEAD\n1 GEDC\n2 VERS 7.0\n0 @I1@ INDI\n1 NAME John /Smith/\n2 NPFX Dr.\n0 TRLR\n",
        )
        .unwrap();
        let mut app = LineageApp::new(None);
        app.import_path(&path);
        let a = PersonId(1);
        assert_eq!(name_part(&app, a, NamePart::Given), "John");
        assert_eq!(name_part(&app, a, NamePart::Surname), "Smith");
        assert_eq!(name_part(&app, a, NamePart::Prefix), "Dr.");
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::NamePart(NamePart::Prefix), " h.c.");
        app.end_text_edit();
        assert_eq!(app.history.undo_len(), start + 1);
        assert_eq!(app.doc.person(a).unwrap().data.name, "Dr. h.c. John Smith");
        let out = dir.join("out.ged");
        assert!(app.export_to(&out));
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains("1 NAME Dr. h.c. John /Smith/\n2 NPFX Dr. h.c.\n2 GIVN John\n"));
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.name, "John Smith");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn structured_names_survive_gedcom_export_and_import() {
        let (mut app, a) = app_with_person();
        type_into(
            &mut app,
            a,
            TextField::NamePart(NamePart::SurnamePrefix),
            "de",
        );
        app.end_text_edit();
        let dir = tempfile_dir("names");
        let path = dir.join("names.ged");
        assert!(app.export_to(&path));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("1 NAME New /de person/\n2 GIVN New\n2 SPFX de\n2 SURN person\n"));
        let mut other = LineageApp::new(None);
        other.import_path(&path);
        let p = other.doc.person(PersonId(1)).unwrap();
        assert_eq!(p.data, app.doc.person(a).unwrap().data);
        let _ = std::fs::remove_dir_all(&dir);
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
        0 @P1@ INDI\n1 NAME Ada /Lovelace/\n1 SEX F\n1 OCCU Mathematician\n0 @P2@ INDI\n1 NAME Byron\n\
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
    fn startup_path_imports_gedcom_and_opens_lineage() {
        let ged = write_ged("startup", SAMPLE_GED);
        let app = LineageApp::new(Some(ged.clone()));
        assert_eq!(app.error, None, "GEDCOM is imported, not parsed as JSON");
        assert_eq!(app.doc.len(), 2);
        assert_eq!(app.path, None, "imported tree has no .lineage file yet");
        assert_eq!(app.import_source.as_deref(), Some(ged.as_path()));
        assert!(app.is_modified(), "imported tree is unsaved");

        // Upper-case and long-form extensions are GEDCOM too.
        let upper = ged.with_extension("GEDCOM");
        std::fs::copy(&ged, &upper).unwrap();
        let app = LineageApp::new(Some(upper.clone()));
        assert_eq!((app.error.as_deref(), app.doc.len()), (None, 2));

        // A .lineage path still goes through the tree loader.
        let saved = temp_path("startup-lineage");
        let (mut src, _) = app_with_person();
        assert!(src.save_to(&saved));
        let app = LineageApp::new(Some(saved.clone()));
        assert_eq!(app.error, None);
        assert_eq!(app.path.as_deref(), Some(saved.as_path()));
        assert_eq!(app.doc.len(), 1);
        assert!(!app.is_modified());

        assert!(is_gedcom_path(Path::new("a/b.Ged")));
        assert!(!is_gedcom_path(Path::new("a/b.lineage")));
        assert!(!is_gedcom_path(Path::new("ged")));
        for p in [ged, upper, saved] {
            let _ = std::fs::remove_file(p);
        }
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
        assert!(app.import_warnings[0].contains("INDI.OCCU"));
        assert_eq!(
            app.doc.person(PersonId(1)).unwrap().data.sex,
            lineage_core::Sex::Female
        );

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
    fn image_export_writes_each_format_without_touching_saved_state() {
        let dir = tempfile_dir("image-export");
        let (mut app, a) = app_with_person();
        let r = app.mutate(|d| d.add_child(a, PersonData::named("Kid")));
        app.apply_add(r);
        let saved = dir.join(format!("family.{FILE_EXTENSION}"));
        assert!(app.save_to(&saved));
        let r = app.mutate(|d| d.add_child(a, PersonData::named("Kid 2")));
        app.apply_add(r);
        assert!(app.is_modified());

        for (ext, magic) in [
            ("svg", &b"<?xml"[..]),
            ("png", b"\x89PNG"),
            ("PDF", b"%PDF-"),
        ] {
            let out = dir.join(format!("tree.{ext}"));
            assert!(app.image_export_to(&out), "{ext}: {:?}", app.error);
            assert!(app.error.is_none());
            assert!(std::fs::read(&out).unwrap().starts_with(magic), "{ext}");
            assert!(app.status.starts_with("Exported tree."), "{}", app.status);
            assert!(app.status.contains("3 people"), "{}", app.status);
        }
        assert!(app.is_modified(), "an image export is not a save");
        assert_eq!(app.path.as_deref(), Some(saved.as_path()));

        // Unsupported extension and unwritable folder both report errors.
        assert!(!app.image_export_to(&dir.join("tree.jpg")));
        assert!(app.error.as_deref().unwrap().contains(".svg, .png or .pdf"));
        assert!(app.status.starts_with("Export failed"), "{}", app.status);
        app.error = None;
        assert!(!app.image_export_to(Path::new("/definitely/not/here/t.png")));
        assert!(app.error.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_export_refuses_to_overwrite_open_or_imported_source() {
        let dir = tempfile_dir("image-export-guard");
        // The open .lineage file, even when given an image name via a link.
        let (mut app, _) = app_with_person();
        let saved = dir.join(format!("family.{FILE_EXTENSION}"));
        assert!(app.save_to(&saved));
        let original = std::fs::read(&saved).unwrap();
        assert!(!app.image_export_to(&saved));
        assert!(app.error.as_deref().unwrap().contains("open tree"));
        #[cfg(unix)]
        {
            let link = dir.join("link.png");
            std::os::unix::fs::symlink(&saved, &link).unwrap();
            app.error = None;
            assert!(!app.image_export_to(&link), "symlink to the open file");
            assert!(app.error.as_deref().unwrap().contains("open tree"));
        }
        assert_eq!(std::fs::read(&saved).unwrap(), original, "not overwritten");

        // The GEDCOM the tree was imported from.
        let ged = dir.join(format!("source.{GEDCOM_EXTENSION}"));
        std::fs::write(
            &ged,
            "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n0 @I1@ INDI\n1 NAME Ann\n0 TRLR\n",
        )
        .unwrap();
        let ged_bytes = std::fs::read(&ged).unwrap();
        let mut app = LineageApp::new(None);
        app.import_path(&ged);
        assert_eq!(app.doc.len(), 1);
        assert!(!app.image_export_to(&ged));
        assert!(app.error.as_deref().unwrap().contains("imported from"));
        assert!(app.status.starts_with("Export failed"));
        assert_eq!(std::fs::read(&ged).unwrap(), ged_bytes, "not overwritten");

        // A different name in the same folder still exports.
        app.error = None;
        assert!(app.image_export_to(&dir.join("source.png")));
        assert!(app.error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extensionless_export_uses_the_chosen_format() {
        let dir = tempfile_dir("image-export-noext");
        let (mut app, _) = app_with_person();
        for (format, magic) in [
            (ExportFormat::Svg, &b"<?xml"[..]),
            (ExportFormat::Png, b"\x89PNG"),
            (ExportFormat::Pdf, b"%PDF-"),
        ] {
            let stem = format!("tree-{}", format.extension());
            assert!(
                app.image_export_as(&dir.join(&stem), format),
                "{:?}",
                app.error
            );
            let written = dir.join(format!("{stem}.{}", format.extension()));
            assert!(
                std::fs::read(&written).unwrap().starts_with(magic),
                "{format:?}"
            );
            assert!(!dir.join(&stem).exists());
            assert!(app.status.contains(format.label()), "{}", app.status);
        }
        // An explicit supported extension wins over the chosen format.
        assert!(app.image_export_as(&dir.join("explicit.svg"), ExportFormat::Pdf));
        assert!(std::fs::read(dir.join("explicit.svg"))
            .unwrap()
            .starts_with(b"<?xml"));
        assert_eq!(
            with_export_extension(Path::new("a/b"), ExportFormat::Pdf),
            PathBuf::from("a/b.pdf")
        );
        assert_eq!(
            with_export_extension(Path::new("a/b.PNG"), ExportFormat::Pdf),
            PathBuf::from("a/b.PNG")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_export_reports_characters_without_a_font() {
        let dir = tempfile_dir("image-export-glyphs");
        let mut app = LineageApp::new(None);
        app.add_unconnected();
        let id = app.selected.unwrap();
        // U+0378 is unassigned, so no font can draw it.
        let r = app.mutate(|d| d.update_person(id, PersonData::named("Ann\u{378}")));
        r.unwrap();
        assert!(app.image_export_to(&dir.join("t.png")));
        assert!(app.status.contains("1 character(s)"), "{}", app.status);
        assert!(app.image_export_to(&dir.join("t.svg")));
        assert!(
            !app.status.contains("character(s)"),
            "SVG uses viewer fonts"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_export_of_empty_tree_succeeds() {
        let dir = tempfile_dir("image-export-empty");
        let mut app = LineageApp::new(None);
        let out = dir.join("empty.pdf");
        assert!(app.image_export_to(&out));
        assert!(std::fs::read(&out).unwrap().starts_with(b"%PDF-"));
        assert!(app.status.contains("0 people"), "{}", app.status);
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
    fn warnings_text_lists_everything() {
        let w: Vec<String> = (0..250).map(|i| format!("w{i}")).collect();
        let s = warnings_text(&w, &[]);
        assert_eq!(s.lines().count(), 251, "no cap");
        assert!(s.starts_with("Import warnings (250):\n• w0\n"));
        assert!(s.ends_with("• w249\n"));
        let both = warnings_text(&w[..1], &["e".to_string()]);
        assert_eq!(
            both,
            "Import warnings (1):\n• w0\n\nExport notes (1):\n• e\n"
        );
        assert_eq!(warnings_text(&[], &[]), "");
    }

    #[test]
    fn import_with_warnings_opens_panel_and_save_as_refuses_source() {
        let ged = write_ged("source", SAMPLE_GED);
        let mut app = LineageApp::new(None);
        app.import_path(&ged);
        assert!(app.show_warnings, "panel opens when there are warnings");
        assert_eq!(app.import_source.as_deref(), Some(ged.as_path()));
        let original = std::fs::read(&ged).unwrap();
        assert!(!app.save_to(&ged));
        assert!(app.error.as_deref().unwrap().contains("imported from"));
        assert_eq!(std::fs::read(&ged).unwrap(), original, "GEDCOM untouched");
        assert!(app.is_modified());

        // Other targets still save; the source stays protected afterwards.
        let saved = temp_path("from-import");
        app.error = None;
        assert!(app.save_to(&saved));
        assert!(!app.save_to(&ged));
        app.new_document();
        assert_eq!(app.import_source, None);
        assert!(!app.show_warnings);
        let _ = std::fs::remove_file(&saved);
        let _ = std::fs::remove_file(&ged);
    }

    #[test]
    fn clean_import_does_not_open_panel() {
        let ged = write_ged(
            "clean",
            "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n0 @I1@ INDI\n1 NAME A\n0 TRLR\n",
        );
        let mut app = LineageApp::new(None);
        app.import_path(&ged);
        assert!(app.import_warnings.is_empty());
        assert!(!app.show_warnings);
        let _ = std::fs::remove_file(&ged);
    }

    #[test]
    fn text_undo_resets_on_selection_and_history_changes() {
        let (mut app, a) = app_with_person();
        assert!(app.take_text_undo_reset(a), "first show");
        assert!(!app.take_text_undo_reset(a), "steady state");
        type_into(&mut app, a, TextField::Name, "x");
        assert!(!app.take_text_undo_reset(a), "own typing keeps text undo");
        app.end_text_edit();
        app.undo();
        assert!(app.take_text_undo_reset(a), "after undo");
        app.redo();
        assert!(app.take_text_undo_reset(a), "after redo");
        let b = app
            .mutate(|d| d.add_person(PersonData::named("B")))
            .unwrap();
        assert!(app.take_text_undo_reset(b), "selection changed");
        assert!(app.take_text_undo_reset(a), "and back");
    }

    #[test]
    fn text_undo_state_is_cleared_in_egui_memory() {
        let ctx = egui::Context::default();
        let wid = TextField::Name.widget_id();
        let mut state = egui::text_edit::TextEditState::default();
        let mut undoer = state.undoer();
        undoer.add_undo(&(Default::default(), "stale".to_string()));
        state.set_undoer(undoer);
        state.store(&ctx, wid);
        assert!(egui::TextEdit::load_state(&ctx, wid)
            .unwrap()
            .undoer()
            .has_undo(&(Default::default(), "now".to_string())));

        clear_text_undo(&ctx, &[]);
        assert!(!egui::TextEdit::load_state(&ctx, wid)
            .unwrap()
            .undoer()
            .has_undo(&(Default::default(), "now".to_string())));

        // The inspector clears it when the selection changes.
        state = egui::TextEdit::load_state(&ctx, wid).unwrap();
        let mut undoer = state.undoer();
        undoer.add_undo(&(Default::default(), "stale".to_string()));
        undoer.add_undo(&(Default::default(), "staler".to_string()));
        state.set_undoer(undoer);
        state.store(&ctx, wid);
        let (mut app, _) = app_with_person();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| app.inspector(ui));
        out.textures_delta.clear();
        // Walk the whole undo stack: nothing from before the reset is left.
        let mut undoer = egui::TextEdit::load_state(&ctx, wid).unwrap().undoer();
        let mut cur = (Default::default(), "zzz".to_string());
        let mut seen = Vec::new();
        while let Some(prev) = undoer.undo(&cur).cloned() {
            seen.push(prev.1.clone());
            cur = prev;
        }
        assert!(!seen.iter().any(|t| t.starts_with("stale")), "{seen:?}");
    }

    #[test]
    fn add_child_with_one_partner_defaults_to_that_partner() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        app.begin_add_child(a);
        let Some(AddChoice::Child {
            options, co_parent, ..
        }) = app.add_choice.clone()
        else {
            panic!("dialog expected");
        };
        assert_eq!(options, vec![b]);
        assert_eq!(co_parent, Some(b));
        let steps = app.history.undo_len();
        let choice = app.add_choice.take().unwrap();
        app.finish_add(choice);
        let kid = app.selected.unwrap();
        assert_eq!(app.doc.parents_of(kid), vec![a, b]);
        assert_eq!(app.history.undo_len(), steps + 1);
    }

    #[test]
    fn add_child_can_choose_single_parent_or_link_co_parent() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        let c = app
            .mutate(|d| d.add_person(PersonData::named("C")))
            .unwrap();
        app.mutate(|d| d.add_child_with(a, Some(c), PersonData::named("AC")))
            .unwrap();

        // A partner and a non-partner co-parent to choose from.
        app.begin_add_child(a);
        let Some(AddChoice::Child {
            options, co_parent, ..
        }) = app.add_choice.clone()
        else {
            panic!("dialog expected");
        };
        assert_eq!(options, vec![b, c]);
        assert_eq!(co_parent, Some(b), "the only partner is preselected");
        app.add_choice = None;

        app.finish_add(AddChoice::Child {
            parent: a,
            options: vec![b, c],
            co_parent: None,
            link_partners: true,
        });
        let solo = app.selected.unwrap();
        assert_eq!(app.doc.parents_of(solo), vec![a]);

        app.finish_add(AddChoice::Child {
            parent: a,
            options: vec![b, c],
            co_parent: Some(c),
            link_partners: true,
        });
        let kid = app.selected.unwrap();
        assert_eq!(app.doc.parents_of(kid), vec![a, c]);
        assert!(app.doc.are_partners(a, c), "opted in");
        app.undo();
        assert!(!app.doc.contains(kid));
        assert!(!app.doc.are_partners(a, c), "one undo step reverts both");
    }

    #[test]
    fn add_child_without_partners_is_immediate() {
        let (mut app, a) = app_with_person();
        app.begin_add_child(a);
        assert_eq!(app.add_choice, None);
        let kid = app.selected.unwrap();
        assert_eq!(app.doc.parents_of(kid), vec![a]);
    }

    #[test]
    fn second_parent_partnership_is_opt_in() {
        let (mut app, kid) = app_with_person();
        app.begin_add_parent(kid);
        assert_eq!(app.add_choice, None, "first parent: no question");
        let p1 = app.doc.parents_of(kid)[0];
        app.selected = Some(kid);
        app.begin_add_parent(kid);
        let Some(AddChoice::Parent {
            existing,
            link_partners,
            ..
        }) = app.add_choice.clone()
        else {
            panic!("dialog expected");
        };
        assert_eq!(existing, p1);
        assert!(!link_partners, "never forced");
        let choice = app.add_choice.take().unwrap();
        app.finish_add(choice);
        let p2 = app.selected.unwrap();
        assert_eq!(app.doc.parents_of(kid), vec![p1, p2]);
        assert!(!app.doc.are_partners(p1, p2));

        app.undo();
        app.finish_add(AddChoice::Parent {
            child: kid,
            existing: p1,
            link_partners: true,
        });
        let p2 = app.selected.unwrap();
        assert!(app.doc.are_partners(p1, p2));
    }

    #[test]
    fn keyboard_navigation_moves_through_the_tree() {
        let mut d = TreeDocument::new();
        let mom = d.add_person(PersonData::named("Mom")).unwrap();
        let dad = d.add_partner(mom, PersonData::named("Dad")).unwrap();
        let k1 = d.add_child(mom, PersonData::named("K1")).unwrap();
        let k2 = d.add_child(mom, PersonData::named("K2")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        let (left, right) = if l.rect(mom).unwrap().x < l.rect(dad).unwrap().x {
            (mom, dad)
        } else {
            (dad, mom)
        };
        let go = |from, nav| navigate(&d, &l, from, nav);
        assert_eq!(go(None, Nav::Down), Some(left), "nothing selected: first");
        assert_eq!(go(Some(left), Nav::Right), Some(right));
        assert_eq!(go(Some(right), Nav::Right), None, "row end");
        assert_eq!(go(Some(right), Nav::Left), Some(left));
        assert_eq!(go(Some(left), Nav::Next), Some(right));
        assert_eq!(go(Some(right), Nav::Next), Some(k1));
        assert_eq!(go(Some(k2), Nav::Next), Some(left), "wraps");
        assert_eq!(go(Some(left), Nav::Prev), Some(k2));
        assert!(matches!(go(Some(left), Nav::Down), Some(k) if k == k1 || k == k2));
        assert!(matches!(go(Some(k1), Nav::Up), Some(p) if p == mom || p == dad));
        assert_eq!(go(Some(k1), Nav::Down), None, "no row below");
        assert_eq!(go(Some(left), Nav::Up), None, "no row above");
    }

    fn run_frame(
        app: &mut LineageApp,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
        out.textures_delta.clear();
        out
    }

    /// Clicks empty canvas space so the canvas takes keyboard focus.
    fn focus_canvas(app: &mut LineageApp, ctx: &egui::Context) {
        let at = pos2(3.0, 400.0);
        run_frame(app, ctx, vec![]);
        for pressed in [true, false] {
            run_frame(
                app,
                ctx,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        // One more frame so the focus lock (Tab/arrows) is in effect.
        run_frame(app, ctx, vec![egui::Event::PointerGone]);
    }

    fn press(app: &mut LineageApp, ctx: &egui::Context, key: Key, modifiers: Modifiers) {
        run_frame(
            app,
            ctx,
            vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
        );
    }

    #[test]
    fn canvas_keyboard_shortcuts() {
        let mut d = TreeDocument::new();
        let mom = d.add_person(PersonData::named("Mom")).unwrap();
        let dad = d.add_partner(mom, PersonData::named("Dad")).unwrap();
        d.add_child(mom, PersonData::named("K1")).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        focus_canvas(&mut app, &ctx);
        app.selected = None;

        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        let first = app.selected.expect("Tab selects the first person");
        assert!(first == mom || first == dad);
        press(&mut app, &ctx, Key::ArrowRight, Modifiers::NONE);
        assert_ne!(app.selected, Some(first), "arrow moved along the row");
        press(&mut app, &ctx, Key::ArrowDown, Modifiers::NONE);
        assert_eq!(
            app.doc.person(app.selected.unwrap()).unwrap().data.name,
            "K1"
        );

        let z = app.camera.zoom;
        press(&mut app, &ctx, Key::Equals, Modifiers::NONE);
        assert!((app.camera.zoom - z * KEY_ZOOM_STEP).abs() < 1e-4);
        press(&mut app, &ctx, Key::Minus, Modifiers::NONE);
        assert!((app.camera.zoom - z).abs() < 1e-4);
        app.camera.zoom = 3.0;
        press(&mut app, &ctx, Key::Num0, Modifiers::NONE);
        run_frame(&mut app, &ctx, vec![]);
        assert!((app.camera.zoom - z).abs() < 1e-3, "0 fits all again");

        press(&mut app, &ctx, Key::Backspace, Modifiers::NONE);
        assert_eq!(app.confirm_delete, app.selected, "asks before deleting");
        assert_eq!(app.doc.len(), 3, "nothing deleted yet");
        app.confirm_delete = None;

        press(&mut app, &ctx, Key::F, Modifiers::COMMAND);
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            ctx.memory(|m| m.has_focus(search_id())),
            "Cmd+F focuses search"
        );
        // With the search field focused, canvas keys no longer apply.
        let sel = app.selected;
        press(&mut app, &ctx, Key::Delete, Modifiers::NONE);
        assert_eq!(app.confirm_delete, None);
        assert_eq!(app.selected, sel);
    }

    /// Runs frames of the whole window at `width` x 800 and returns where
    /// the status bar drew its parts.
    fn status_bar_at(app: &mut LineageApp, width: f32) -> StatusLayout {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
            out.textures_delta.clear();
        }
        app.status_layout
    }

    #[test]
    fn long_status_never_overlaps_the_shortcut_hint() {
        let notice = "Opened A. J. Taylor's Family Tree.lineage (42 people). Older file \
                      format (version 1): saving upgrades it to version 2 and keeps the \
                      original as A. J. Taylor's Family Tree.lineage.v1.bak";
        for warnings in [false, true] {
            let mut app = LineageApp::new(None);
            app.status = notice.into();
            if warnings {
                app.import_warnings = vec!["Unknown tag _FOO".into(); 3];
            }
            for width in [1280.0, 800.0, 520.0, 320.0] {
                let layout = status_bar_at(&mut app, width);
                let what = format!("width {width}, warnings {warnings}");
                let status = layout.status.expect("status drawn");
                assert!(status.width() > 0.0, "{what}");
                assert!(status.right() <= width, "{what}: {status:?}");
                let mut right_of_status = status.right();
                if warnings {
                    let button = layout.warnings.expect("warnings button drawn");
                    assert!(
                        status.right() <= button.left(),
                        "{what}: {status:?} {button:?}"
                    );
                    right_of_status = button.right();
                } else {
                    assert_eq!(layout.warnings, None, "{what}");
                }
                match layout.hint {
                    Some(hint) => {
                        assert!(
                            right_of_status <= hint.left(),
                            "{what}: status ends at {right_of_status}, hint {hint:?}"
                        );
                        assert!(hint.right() <= width, "{what}: {hint:?}");
                        assert!(status.width() >= STATUS_MIN_WIDTH - 1.0, "{what}");
                    }
                    None => assert!(width < 800.0, "{what}: hint dropped too early"),
                }
                if width >= 1280.0 {
                    assert!(layout.hint.is_some(), "{what}: hint shown at typical width");
                }
            }
        }
    }

    #[test]
    fn status_hint_shortens_then_hides_as_space_runs_out() {
        let width = |hint: &str| hint.len() as f32 * 6.0;
        let full = width(STATUS_HINTS[0]);
        let short = width(STATUS_HINTS[1]);
        let (hint, left) = status_bar_split(2000.0, 0.0, 8.0, width);
        assert_eq!(hint, Some(STATUS_HINTS[0]));
        assert_eq!(left, 2000.0 - full - 8.0);
        let room = STATUS_MIN_WIDTH + short + 8.0;
        assert_eq!(
            status_bar_split(room, 0.0, 8.0, width).0,
            Some(STATUS_HINTS[1])
        );
        assert_eq!(
            status_bar_split(room + 50.0, 50.0, 8.0, width).0,
            Some(STATUS_HINTS[1])
        );
        assert_eq!(
            status_bar_split(room - 1.0, 0.0, 8.0, width),
            (None, room - 1.0)
        );
        assert_eq!(status_bar_split(10.0, 40.0, 8.0, width), (None, 0.0));
    }

    /// Runs one frame that dispatches `action` before the UI, as the native
    /// menu does.
    fn dispatch_frame(app: &mut LineageApp, ctx: &egui::Context, action: MenuAction) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            app.dispatch(ui.ctx(), action);
            app.frame_ui(ui);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn theme_defaults_to_light_and_toggles_from_menu_and_shortcut() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.theme, Theme::Light);
        assert!(!ctx.global_style().visuals.dark_mode);

        dispatch_frame(&mut app, &ctx, MenuAction::ToggleTheme);
        assert_eq!(app.theme, Theme::Dark);
        assert_eq!(app.palette(), Theme::Dark.palette());
        assert_eq!(app.status, "Dark theme");
        run_frame(&mut app, &ctx, vec![]);
        assert!(ctx.global_style().visuals.dark_mode, "egui widgets follow");

        press(
            &mut app,
            &ctx,
            Key::L,
            Modifiers::COMMAND | Modifiers::SHIFT,
        );
        assert_eq!(app.theme, Theme::Light);
        run_frame(&mut app, &ctx, vec![]);
        assert!(!ctx.global_style().visuals.dark_mode);
    }

    #[test]
    fn menu_undo_redo_drive_history() {
        let (mut app, _) = app_with_person();
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::Undo);
        assert!(app.doc.is_empty());
        dispatch_frame(&mut app, &ctx, MenuAction::Redo);
        assert_eq!(app.doc.len(), 1);
    }

    #[test]
    fn menu_undo_with_text_focus_is_left_to_the_text_field() {
        let (mut app, id) = app_with_person();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            ctx.memory(|m| m.has_focus(TextField::Name.widget_id())),
            "new person focuses the name field"
        );
        let before = app.doc.person(id).unwrap().data.name.clone();
        run_frame(&mut app, &ctx, vec![egui::Event::Text("Ann".into())]);
        assert_eq!(
            app.doc.person(id).unwrap().data.name,
            format!("{before}Ann")
        );

        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            app.dispatch(ui.ctx(), MenuAction::Undo);
            let forwarded = ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key { key: Key::Z, pressed: true, modifiers, .. }
                        if modifiers.command && !modifiers.shift)
                })
            });
            assert!(forwarded, "Cmd+Z is handed to the focused field");
            app.frame_ui(ui);
        });
        out.textures_delta.clear();
        assert_eq!(app.doc.len(), 1, "History undo did not remove the person");
        assert_eq!(
            app.doc.person(id).unwrap().data.name,
            before,
            "the field's own text undo ran"
        );
    }

    #[test]
    fn menu_new_and_quit_respect_unsaved_changes() {
        let (mut app, _) = app_with_person();
        let ctx = egui::Context::default();
        assert!(app.is_modified());
        app.dispatch(&ctx, MenuAction::New);
        assert_eq!(app.confirm_discard, Some(PendingAction::New));
        assert_eq!(app.doc.len(), 1, "nothing discarded yet");
        app.confirm_discard = None;

        app.dispatch(&ctx, MenuAction::Quit);
        assert_eq!(app.confirm_discard, Some(PendingAction::Quit));
        assert!(!app.allow_close);
        app.confirm_discard = None;

        let mut clean = LineageApp::new(None);
        clean.dispatch(&ctx, MenuAction::Quit);
        assert_eq!(clean.confirm_discard, None);
        assert!(clean.allow_close, "unmodified tree quits at once");

        let mut clean = LineageApp::new(None);
        clean.add_unconnected();
        clean.history.mark_saved();
        clean.dispatch(&ctx, MenuAction::New);
        assert!(
            clean.doc.is_empty(),
            "saved tree is replaced without asking"
        );
    }

    #[test]
    fn menu_actions_are_ignored_while_a_modal_is_open() {
        let (mut app, id) = app_with_person();
        let ctx = egui::Context::default();
        app.confirm_delete = Some(id);
        for action in [
            MenuAction::ToggleTheme,
            MenuAction::Undo,
            MenuAction::New,
            MenuAction::About,
            MenuAction::FindDuplicates,
            MenuAction::FindRelationship,
            MenuAction::ValidateTree,
            MenuAction::Timeline,
        ] {
            app.dispatch(&ctx, action);
        }
        assert_eq!(app.theme, Theme::Light);
        assert_eq!(app.doc.len(), 1);
        assert_eq!(app.confirm_discard, None);
        assert!(!app.show_about);
        assert!(app.duplicates.is_none());
        assert!(app.relationship.is_none());
        assert!(app.validation.is_none());
        assert!(app.timeline.is_none());
    }

    #[test]
    fn menu_zoom_and_fit_act_on_the_canvas() {
        let mut d = TreeDocument::new();
        let mom = d.add_person(PersonData::named("Mom")).unwrap();
        d.add_child(mom, PersonData::named("Kid")).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let z = app.camera.zoom;

        dispatch_frame(&mut app, &ctx, MenuAction::ZoomIn);
        assert!((app.camera.zoom - z * KEY_ZOOM_STEP).abs() < 1e-4);
        dispatch_frame(&mut app, &ctx, MenuAction::ZoomOut);
        assert!((app.camera.zoom - z).abs() < 1e-4);
        app.camera.zoom = 3.0;
        dispatch_frame(&mut app, &ctx, MenuAction::FitAll);
        assert!((app.camera.zoom - z).abs() < 1e-3, "Fit All refits");
    }

    #[test]
    fn menu_about_opens_and_closes_dialog() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::About);
        assert!(app.show_about);
        assert!(app.modal_open(), "About pauses shortcuts like other modals");
        assert!(app.about_icon.is_some(), "icon texture uploaded");
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert!(!app.show_about, "Escape closes it");
    }

    // ----- duplicate detection ------------------------------------------

    fn named(name: &str, birth: &str) -> PersonData {
        PersonData {
            birth: birth.into(),
            ..PersonData::named(name)
        }
    }

    /// A tree with one likely duplicate pair (the two John Smiths) among
    /// related people, so the two cards sit apart on the canvas.
    fn duplicate_tree() -> (TreeDocument, PersonId, PersonId) {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("John Smith", "1900")).unwrap();
        let wife = d.add_partner(a, named("Ann Lee", "1902")).unwrap();
        let kid = d
            .add_child_with(a, Some(wife), named("Kate Smith", "1930"))
            .unwrap();
        let b = d.add_partner(kid, named("John Smith", "1900")).unwrap();
        (d, a, b)
    }

    #[test]
    fn menu_find_duplicates_lists_pairs_and_jumps_to_each_person() {
        let (d, a, b) = duplicate_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d.clone(), None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);

        dispatch_frame(&mut app, &ctx, MenuAction::FindDuplicates);
        assert!(app.duplicates.is_some(), "panel opens");
        assert!(!app.modal_open(), "the panel is not modal");
        run_frame(&mut app, &ctx, vec![]); // renders while scanning
        app.wait_for_duplicate_scan();
        let visible = app.visible_duplicates();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].pair(), (a, b));
        assert!(visible[0]
            .reasons
            .iter()
            .any(|r| r == "Same birth date (1900)"));
        assert_eq!(app.doc, d, "finding duplicates changes nothing");
        assert!(!app.is_modified());

        for id in [b, a] {
            app.jump_to(id);
            run_frame(&mut app, &ctx, vec![]);
            assert_eq!(app.selected, Some(id));
            let (cx, cy) = app.layout.rect(id).unwrap().center();
            assert_eq!(app.camera.center, pos2(cx, cy), "camera centred on {id}");
        }
        assert!(app.duplicates.is_some(), "panel stays open while jumping");
    }

    #[test]
    fn newer_requests_cancel_the_running_scan_and_run_one_at_a_time() {
        let (d, a, b) = duplicate_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        app.request_duplicate_scan();
        let first = app.duplicate_worker.as_ref().unwrap();
        let (first_request, first_cancel) = (first.request, Arc::clone(&first.cancel));

        // Undo/redo or Refresh while scanning: no second thread starts.
        app.request_duplicate_scan();
        app.request_duplicate_scan();
        let worker = app.duplicate_worker.as_ref().unwrap();
        assert_eq!(worker.request, first_request, "still the one worker");
        assert!(first_cancel.load(Ordering::Relaxed), "first scan cancelled");
        assert_eq!(app.duplicates.as_ref().unwrap().request, first_request + 2);

        // Once it stops, only the newest request runs, and its result shows.
        app.wait_for_duplicate_scan();
        assert!(app.duplicate_worker.is_none());
        assert_eq!(app.visible_duplicates()[0].pair(), (a, b));
    }

    #[test]
    fn closing_and_reopening_the_panel_keeps_one_scan_thread() {
        let (d, a, b) = duplicate_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        app.dispatch(&ctx, MenuAction::FindDuplicates);
        let worker = app.duplicate_worker.as_ref().expect("scanning");
        let (first_request, cancel) = (worker.request, Arc::clone(&worker.cancel));

        app.close_duplicates_panel();
        assert!(app.duplicates.is_none());
        assert!(cancel.load(Ordering::Relaxed), "closing cancels the scan");
        assert!(
            app.duplicate_worker.is_some(),
            "still tracked until it stops"
        );

        // Reopen while the old thread may still run: it is not replaced.
        app.dispatch(&ctx, MenuAction::FindDuplicates);
        if let Some(worker) = &app.duplicate_worker {
            assert!(
                worker.request == first_request || worker.request == app.duplicate_request,
                "the old thread or, once it stopped, the new one: never both"
            );
        }
        app.wait_for_duplicate_scan();
        assert!(app.duplicate_worker.is_none());
        assert_eq!(app.visible_duplicates()[0].pair(), (a, b));

        // A thread that finishes after the panel closed is just reaped.
        app.request_duplicate_scan();
        app.close_duplicates_panel();
        app.wait_for_duplicate_scan();
        assert!(app.duplicate_worker.is_none());
        assert!(app.duplicates.is_none(), "stays closed");
        run_frame(&mut app, &ctx, vec![]);
    }

    #[test]
    fn failing_to_start_a_scan_is_reported_without_scanning() {
        let (d, _, _) = duplicate_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        app.fail_duplicate_spawn = true;
        app.request_duplicate_scan();
        let panel = app.duplicates.as_ref().unwrap();
        assert!(app.duplicate_worker.is_none());
        assert!(panel.result.is_none(), "nothing scanned on the UI thread");
        let error = panel.error.as_deref().unwrap();
        assert!(
            error.starts_with("Could not start the duplicate scan"),
            "{error}"
        );
        assert_eq!(app.status, error);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]); // the error renders

        app.fail_duplicate_spawn = false;
        app.request_duplicate_scan();
        assert!(app.duplicates.as_ref().unwrap().error.is_none());
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates().len(), 1);
    }

    #[test]
    fn dismissing_a_truncated_list_brings_in_the_next_pair() {
        let mut d = TreeDocument::new();
        // 21 identical names: 210 pairs, more than the limit of 200.
        for _ in 0..21 {
            d.add_person(named("Ann Lee", "")).unwrap();
        }
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        app.request_duplicate_scan();
        app.wait_for_duplicate_scan();
        let scan = &app.duplicates.as_ref().unwrap().result.as_ref().unwrap().1;
        assert!(scan.truncated());
        assert_eq!(scan.total, 210);
        let listed: Vec<_> = app.visible_duplicates().iter().map(|c| c.pair()).collect();
        assert_eq!(listed.len(), DEFAULT_CANDIDATE_LIMIT);

        for &pair in &listed {
            app.dismiss_duplicate(pair);
        }
        app.wait_for_duplicate_scan();
        let scan = &app.duplicates.as_ref().unwrap().result.as_ref().unwrap().1;
        assert_eq!(scan.total, 10, "dismissed pairs are left out of the scan");
        let next = app.visible_duplicates();
        assert_eq!(next.len(), 10, "lower-ranked pairs are now listed");
        assert!(next.iter().all(|c| !listed.contains(&c.pair())));

        // Show again lists the dismissed pairs once more.
        app.restore_dismissed_duplicates();
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates().len(), DEFAULT_CANDIDATE_LIMIT);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
    }

    #[test]
    fn dismissed_duplicates_stay_hidden_until_the_tree_is_replaced() {
        let (d, a, b) = duplicate_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d.clone(), None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::FindDuplicates);
        app.wait_for_duplicate_scan();
        app.dismiss_duplicate((a, b));
        assert!(app.visible_duplicates().is_empty());
        assert_eq!(app.duplicate_counts(), (0, 1, 0));
        run_frame(&mut app, &ctx, vec![]); // empty state renders
        app.request_duplicate_scan();
        app.wait_for_duplicate_scan();
        assert!(
            app.visible_duplicates().is_empty(),
            "refresh keeps dismissals"
        );

        // Open (any document replacement) clears dismissals and rescans.
        app.replace_document(d.clone(), None);
        assert!(app.dismissed_duplicates.is_empty());
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates().len(), 1);

        // New clears them too.
        app.dismiss_duplicate((a, b));
        app.new_document();
        assert!(app.dismissed_duplicates.is_empty());
        app.wait_for_duplicate_scan();
        assert!(app.visible_duplicates().is_empty(), "empty tree");

        // Import clears them and rescans the imported tree.
        app.dismiss_duplicate((PersonId(1), PersonId(2)));
        let ged = write_ged(
            "dups",
            "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n0 @I1@ INDI\n1 NAME Ann /Lee/\n\
             0 @I2@ INDI\n1 NAME Ann /Lee/\n0 TRLR\n",
        );
        app.import_path(&ged);
        assert!(app.dismissed_duplicates.is_empty());
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates().len(), 1);
        let _ = std::fs::remove_file(ged);
    }

    #[test]
    fn undo_reusing_an_id_does_not_keep_a_dismissal_or_stale_scan() {
        let mut app = LineageApp::new(None);
        let mut d = TreeDocument::new();
        let a = d.add_person(named("Ann Lee", "")).unwrap();
        app.replace_document(d, None);
        let b = app.mutate(|d| d.add_person(named("Ann Lee", ""))).unwrap();
        app.request_duplicate_scan();
        app.wait_for_duplicate_scan();
        app.dismiss_duplicate((a, b));
        assert!(app.visible_duplicates().is_empty());

        // Undo the second Ann; a new, different duplicate gets the same id.
        app.undo();
        assert!(
            app.dismissed_duplicates.is_empty(),
            "undo clears dismissals"
        );
        assert!(
            app.duplicates.as_ref().unwrap().result.is_none(),
            "stale scan dropped"
        );
        let c = app.mutate(|d| d.add_person(named("Ann Lee", "1950")));
        assert_eq!(c, Ok(b), "id reused");
        app.request_duplicate_scan();
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates()[0].pair(), (a, b), "listed again");

        // Redo invalidates in the same way.
        app.dismiss_duplicate((a, b));
        app.undo();
        app.redo();
        assert!(app.dismissed_duplicates.is_empty());
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates().len(), 1);
    }

    // ----- person merging -------------------------------------------------

    /// Two John Smiths who are the same person: A has a wife and child, B
    /// has a parent, the same wife (a duplicate link), a second child and
    /// notes.
    fn mergeable_tree() -> (TreeDocument, PersonId, PersonId) {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("John Smith", "1900")).unwrap();
        let wife = d.add_partner(a, named("Ann Lee", "1902")).unwrap();
        let kid = d
            .add_child_with(a, Some(wife), named("Kate Smith", "1930"))
            .unwrap();
        let b = d
            .add_person(PersonData {
                birth_place: "York".into(),
                notes: "Farmer".into(),
                sex: lineage_core::Sex::Male,
                ..named("John Smith", "1900")
            })
            .unwrap();
        d.add_parent(b, named("Old Smith", "1870")).unwrap();
        d.link_partners(b, wife).unwrap();
        d.add_child_with(b, Some(wife), named("Tom Smith", "1932"))
            .unwrap();
        assert_eq!(d.children_of(a), vec![kid]);
        (d, a, b)
    }

    #[test]
    fn merge_from_find_duplicates_commits_one_undo_step() {
        let (d, a, b) = mergeable_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d.clone(), None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        dispatch_frame(&mut app, &ctx, MenuAction::FindDuplicates);
        app.wait_for_duplicate_scan();
        let pair = app.visible_duplicates()[0].pair();
        assert_eq!(pair, (a, b));

        // Select, focus and collapse the person that will be absorbed.
        app.selected = Some(b);
        app.set_focus(BranchFocus::Lineage(b));
        app.collapsed.insert(b);
        let undo_before = app.history.undo_len();

        app.open_merge(pair.0, pair.1);
        assert!(app.modal_open(), "the merge dialog is modal");
        run_frame(&mut app, &ctx, vec![]); // renders the dialog
        let plan = &app.merge.as_ref().unwrap().plan;
        assert_eq!((plan.keep, plan.absorb), (a, b));
        assert_eq!(plan.choices.birth_place, MergeFieldChoice::Absorb);
        assert_eq!(plan.choices.sex, MergeFieldChoice::Absorb);
        assert_eq!(plan.choices.notes, NotesChoice::Absorb);

        // Toggle choices; the preview follows.
        app.set_merge_choice(MergeField::BirthPlace, MergeFieldChoice::Keep);
        app.set_merge_notes(NotesChoice::Combine);
        let preview = app.merge_preview().unwrap().unwrap();
        assert!(preview.merged.birth_place.is_empty());
        assert_eq!(preview.merged.notes, "Farmer");
        assert_eq!(preview.transferred_parents.len(), 1);
        assert_eq!(preview.deduplicated_links, 1, "shared wife");
        assert!(!preview.is_blocked());
        app.set_merge_choice(MergeField::BirthPlace, MergeFieldChoice::Absorb);

        // Swap twice returns to the original plan.
        let original = app.merge.as_ref().unwrap().plan.clone();
        app.swap_merge();
        assert_eq!(app.merge.as_ref().unwrap().plan.keep, b);
        app.swap_merge();
        assert_eq!(app.merge.as_ref().unwrap().plan, original);
        run_frame(&mut app, &ctx, vec![]);

        assert!(app.execute_merge());
        assert!(app.merge.is_none(), "dialog closes");
        assert!(!app.doc.contains(b));
        let kept = app.doc.person(a).unwrap();
        assert_eq!(kept.data.birth_place, "York");
        assert_eq!(kept.data.sex, lineage_core::Sex::Male);
        assert_eq!(app.doc.parents_of(a).len(), 1);
        assert_eq!(app.doc.partners_of(a).len(), 1);
        assert_eq!(app.doc.children_of(a).len(), 2);
        assert_eq!(app.selected, Some(a), "selection moves to the kept person");
        assert_eq!(app.focus, BranchFocus::Lineage(a));
        assert!(app.collapsed.contains(&a) && !app.collapsed.contains(&b));
        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");
        assert!(app.is_modified());
        run_frame(&mut app, &ctx, vec![]);
        let merged = app.doc.clone();

        app.undo();
        assert_eq!(app.doc, d, "undo restores both people and every link");
        assert_eq!(app.selected, Some(b));
        run_frame(&mut app, &ctx, vec![]);
        app.redo();
        assert_eq!(app.doc, merged, "redo merges again identically");
        run_frame(&mut app, &ctx, vec![]);
        app.undo();
        assert_eq!(app.doc, d);
    }

    #[test]
    fn blocked_merge_disables_commit_and_changes_nothing() {
        // B is the partner of A's daughter: merging would make A partner of
        // their own child.
        let (d, a, b) = duplicate_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(d.clone(), None);
        let ctx = egui::Context::default();
        app.open_merge(a, b);
        run_frame(&mut app, &ctx, vec![]);
        let preview = app.merge_preview().unwrap().unwrap();
        assert!(preview.is_blocked());
        let undo_before = app.history.undo_len();
        assert!(!app.execute_merge());
        assert!(app.status.starts_with("Merge failed"), "{}", app.status);
        assert_eq!(app.doc, d);
        assert_eq!(app.history.undo_len(), undo_before);
        assert!(app.merge.is_some(), "dialog stays open");
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert!(app.merge.is_none(), "Escape cancels");
        assert_eq!(app.doc, d);

        app.open_merge(a, a);
        assert!(app.merge.is_none(), "self-merge never opens");
    }

    #[test]
    fn merge_dialog_shows_dynasty_fields_while_module_disabled() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("Alfred", "849")).unwrap();
        let b = d
            .add_person(PersonData {
                house: "Wessex".into(),
                is_ruler: true,
                ..named("Alfred", "849")
            })
            .unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        assert!(!app.modules.has(dynasty::INSPECTOR));
        let ctx = egui::Context::default();
        app.open_merge(a, b);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.execute_merge());
        let p = app.doc.person(a).unwrap();
        assert_eq!(p.house(), Some("Wessex"));
        assert!(p.data.is_ruler, "kept although the module is off");
    }

    #[test]
    fn find_duplicates_shows_empty_state_and_tracks_edits() {
        let mut app = LineageApp::new(None);
        let mut d = TreeDocument::new();
        let a = d.add_person(named("Ann Lee", "")).unwrap();
        let other = d.add_person(named("Bob Ray", "")).unwrap();
        let third = d.add_person(named("Ann Lee", "")).unwrap();
        d.delete_person(third).unwrap();
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::FindDuplicates);
        app.wait_for_duplicate_scan();
        assert!(app.visible_duplicates().is_empty());
        assert_eq!(app.duplicate_counts(), (0, 0, 0));
        run_frame(&mut app, &ctx, vec![]);

        // Rename Bob to Ann: the scan is stale until refreshed.
        app.edit_text(other, TextField::Name, PersonData::named("Ann Lee"));
        let scanned = app.duplicates.as_ref().unwrap().result.as_ref().unwrap().0;
        assert_ne!(scanned, app.revision);
        app.request_duplicate_scan();
        app.wait_for_duplicate_scan();
        assert_eq!(app.visible_duplicates()[0].pair(), (a, other));

        // A pair whose person was deleted disappears without a rescan and
        // is counted as deleted, not dismissed.
        app.delete(other);
        assert!(app.visible_duplicates().is_empty());
        assert_eq!(app.duplicate_counts(), (0, 0, 1));
        run_frame(&mut app, &ctx, vec![]);
    }

    // ----- place autocomplete and auto-format --------------------------

    #[test]
    fn blur_normalizes_place_within_the_typing_step() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::BirthPlace, "  chicago ,  il , usa ");
        app.end_text_edit_on_blur();
        let place = |app: &LineageApp| app.doc.person(a).unwrap().data.birth_place.clone();
        assert_eq!(place(&app), "Chicago, IL, USA");
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "typing + format = one step"
        );
        app.undo();
        assert_eq!(place(&app), "", "one undo reverts typing and formatting");
        app.redo();
        assert_eq!(
            place(&app),
            "Chicago, IL, USA",
            "redo restores the formatted text"
        );
        assert_eq!(app.history.undo_len(), start + 1);
    }

    #[test]
    fn blur_normalizes_marriage_place_and_leaves_other_fields_alone() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        let start = app.history.undo_len();
        type_marriage(&mut app, a, TextField::MarriagePlace(b), "st. louis,mo");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.marriage(a, b).unwrap().place, "St. Louis, MO");
        assert_eq!(app.history.undo_len(), start + 1);
        app.undo();
        assert_eq!(app.doc.marriage(a, b).unwrap().place, "");

        type_into(&mut app, a, TextField::Notes, "  lower  case ");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.person(a).unwrap().data.notes, "  lower  case ");
    }

    #[test]
    fn save_while_typing_a_place_formats_it_inside_the_typing_step() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::BirthPlace, "leeds ,  england");
        let path = temp_path("place-save");
        assert!(app.save_to(&path));
        assert_eq!(birth_place(&app, a), "Leeds, England");
        let saved = lineage_core::load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            saved.person(a).unwrap().data.birth_place,
            "Leeds, England",
            "the file holds the formatted place"
        );
        assert!(
            !app.is_modified(),
            "formatting is saved, not a pending change"
        );
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "typing + format = one step"
        );
        app.undo();
        assert_eq!(birth_place(&app, a), "");
    }

    #[test]
    fn new_and_close_confirmation_format_the_focused_place_first() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::DeathPlace, "york");
        app.request(PendingAction::New);
        assert_eq!(app.confirm_discard, Some(PendingAction::New));
        assert_eq!(app.doc.person(a).unwrap().data.death_place, "York");
        assert_eq!(app.history.undo_len(), start + 1);
        app.confirm_discard = None;

        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        let start = app.history.undo_len();
        type_marriage(&mut app, a, TextField::MarriagePlace(b), "ely");
        request_close(&mut app);
        assert_eq!(app.confirm_discard, Some(PendingAction::Quit));
        assert_eq!(app.doc.marriage(a, b).unwrap().place, "Ely");
        assert_eq!(app.history.undo_len(), start + 1);
    }

    #[test]
    fn switching_fields_in_one_frame_keeps_the_formatted_place() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::BirthPlace, "leeds");
        // The inspector copied the person before the place session was
        // finished: that copy still holds the unformatted place.
        let mut stale = app.doc.person(a).unwrap().data.clone();
        stale.name.push('X');
        app.edit_text(a, TextField::Name, stale);
        let data = &app.doc.person(a).unwrap().data;
        assert_eq!(data.birth_place, "Leeds", "formatted, not overwritten");
        assert!(data.name.ends_with('X'));
        assert_eq!(app.history.undo_len(), start + 2, "one step per field");
        app.undo();
        let data = &app.doc.person(a).unwrap().data;
        assert_eq!(data.birth_place, "Leeds");
        assert!(!data.name.ends_with('X'));
        app.undo();
        assert_eq!(birth_place(&app, a), "");

        // Same for a partnership's place followed by its date.
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        type_marriage(&mut app, a, TextField::MarriagePlace(b), "ely");
        let mut stale = app.doc.marriage(a, b).unwrap().clone();
        stale.date.push('1');
        app.edit_marriage(a, b, TextField::MarriageDate(b), stale);
        let m = app.doc.marriage(a, b).unwrap();
        assert_eq!((m.place.as_str(), m.date.as_str()), ("Ely", "1"));
    }

    #[test]
    fn switching_fields_through_the_ui_formats_the_place_left() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::DeathPlace, "zzqx  town");
        // Click-free switch: focus another field and type in the same frame.
        ctx.memory_mut(|m| m.request_focus(TextField::Notes.widget_id()));
        run_frame(&mut app, &ctx, vec![egui::Event::Text("n".into())]);
        run_frame(&mut app, &ctx, vec![]);
        let data = &app.doc.person(a).unwrap().data;
        assert_eq!(data.death_place, "Zzqx Town");
        assert_eq!(data.notes, "n");
    }

    #[test]
    fn already_formatted_place_and_disabled_setting_are_left_as_typed() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::DeathPlace, "McAllen, Texas");
        app.end_text_edit_on_blur();
        assert_eq!(
            app.doc.person(a).unwrap().data.death_place,
            "McAllen, Texas"
        );

        app.toggle_auto_format_places();
        assert!(!app.auto_format_places);
        type_into(&mut app, a, TextField::BirthPlace, " leeds ,england");
        app.end_text_edit_on_blur();
        assert_eq!(
            app.doc.person(a).unwrap().data.birth_place,
            " leeds ,england"
        );
    }

    #[test]
    fn undo_closing_a_place_session_does_not_reformat_or_clear_redo() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::BirthPlace, "leeds");
        app.end_text_edit_on_blur();
        type_into(&mut app, a, TextField::BirthPlace, ", england");
        app.undo();
        // The field then blurs; the session is already closed by undo.
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.person(a).unwrap().data.birth_place, "Leeds");
        assert!(app.history.can_redo(), "redo survives the blur");
    }

    #[test]
    fn auto_format_setting_toggles_from_menu_and_persists() {
        #[derive(Default)]
        struct Mem(std::collections::HashMap<String, String>);
        impl eframe::Storage for Mem {
            fn get_string(&self, key: &str) -> Option<String> {
                self.0.get(key).cloned()
            }
            fn set_string(&mut self, key: &str, value: String) {
                self.0.insert(key.to_owned(), value);
            }
            fn remove_string(&mut self, key: &str) {
                self.0.remove(key);
            }
            fn flush(&mut self) {}
        }
        let mut app = LineageApp::new(None);
        assert!(app.auto_format_places, "on by default");
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::ToggleAutoFormatPlaces);
        assert!(!app.auto_format_places);
        let mut mem = Mem::default();
        eframe::App::save(&mut app, &mut mem);
        assert_eq!(mem.0[AUTO_FORMAT_PLACES_KEY], "false");
        dispatch_frame(&mut app, &ctx, MenuAction::ToggleAutoFormatPlaces);
        eframe::App::save(&mut app, &mut mem);
        assert_eq!(mem.0[AUTO_FORMAT_PLACES_KEY], "true");
    }

    /// An app showing person A (selected) with the given field focused and
    /// `text` typed into it through egui, so its suggestion popup is open.
    fn typed_place(app: &mut LineageApp, ctx: &egui::Context, field: TextField, text: &str) {
        run_frame(app, ctx, vec![]);
        ctx.memory_mut(|m| m.request_focus(field.widget_id()));
        run_frame(app, ctx, vec![]);
        run_frame(app, ctx, vec![egui::Event::Text(text.into())]);
        // The popup intercepts keys from the frame after it opens.
        run_frame(app, ctx, vec![]);
    }

    fn popup_rect(ctx: &egui::Context, field: TextField) -> Option<Rect> {
        let id = field.widget_id().with("completion_popup");
        ctx.memory(|m| m.area_rect(id))
    }

    fn birth_place(app: &LineageApp, id: PersonId) -> String {
        app.doc.person(id).unwrap().data.birth_place.clone()
    }

    #[test]
    fn tab_accepts_first_suggestion_preferring_tree_places() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_person(PersonData::named("B")))
            .unwrap();
        let mut data = app.doc.person(b).unwrap().data.clone();
        data.death_place = "Chiswick, London".into();
        app.mutate(|d| d.update_person(b, data)).unwrap();
        app.selected = Some(a);
        let start = app.history.undo_len();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::BirthPlace, "chi");
        assert_eq!(birth_place(&app, a), "chi");
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_eq!(birth_place(&app, a), "Chiswick, London", "tree place first");
        assert_eq!(
            app.text_focus,
            Some((a, TextField::BirthPlace)),
            "Tab accepted instead of moving focus"
        );
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "typing + accept = one step"
        );
        app.undo();
        assert_eq!(birth_place(&app, a), "");
        app.redo();
        assert_eq!(birth_place(&app, a), "Chiswick, London");
    }

    #[test]
    fn arrow_keys_select_and_enter_accepts() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::BirthPlace, "chi");
        // Gazetteer order: "Chiang Mai, Thailand", "Chiapas, Mexico",
        // "Chicago, Cook County, Illinois, United States", …
        press(&mut app, &ctx, Key::ArrowDown, Modifiers::NONE);
        press(&mut app, &ctx, Key::ArrowDown, Modifiers::NONE);
        press(&mut app, &ctx, Key::ArrowUp, Modifiers::NONE);
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(birth_place(&app, a), "Chiapas, Mexico");
        assert_eq!(
            app.text_focus,
            Some((a, TextField::BirthPlace)),
            "focus kept"
        );
    }

    #[test]
    fn escape_hides_popup_and_enter_then_blurs_with_formatting() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::BirthPlace, "chi");
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            birth_place(&app, a),
            "Chi",
            "kept typed text, formatted on blur"
        );
        assert_eq!(app.text_edit, None, "session closed");
    }

    #[test]
    fn clicking_a_suggestion_accepts_it_into_the_marriage_place() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        app.selected = Some(a);
        let field = TextField::MarriagePlace(b);
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, field, "züri");
        let rect = popup_rect(&ctx, field).expect("popup shown");
        let at = rect.center();
        run_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            run_frame(
                &mut app,
                &ctx,
                vec![egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        // The middle of "Zürich, Switzerland", "Zürich, Zürich, Switzerland"
        // and "Winterthur, Zürich, Switzerland".
        assert_eq!(
            app.doc.marriage(a, b).unwrap().place,
            "Zürich, Zürich, Switzerland"
        );
        assert_eq!(
            app.text_focus,
            Some((a, field)),
            "click kept focus in the field"
        );
    }

    // ----- date hints and auto-format ------------------------------------

    fn birth(app: &LineageApp, id: PersonId) -> String {
        app.doc.person(id).unwrap().data.birth.clone()
    }

    #[test]
    fn blur_normalizes_date_within_the_typing_step() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::Birth, "February 15, 1944");
        app.end_text_edit_on_blur();
        assert_eq!(birth(&app, a), "15 Feb 1944");
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "typing + format = one step"
        );
        app.undo();
        assert_eq!(birth(&app, a), "", "one undo reverts typing and formatting");
        app.redo();
        assert_eq!(birth(&app, a), "15 Feb 1944");

        type_into(&mut app, a, TextField::Death, "c. 1920");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.person(a).unwrap().data.death, "Abt 1920");
    }

    #[test]
    fn blur_normalizes_marriage_date() {
        let (mut app, a) = app_with_person();
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        let start = app.history.undo_len();
        type_marriage(
            &mut app,
            a,
            TextField::MarriageDate(b),
            "between 1880 and 1890",
        );
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.marriage(a, b).unwrap().date, "Bet 1880 and 1890");
        assert_eq!(app.history.undo_len(), start + 1);
        app.undo();
        assert_eq!(app.doc.marriage(a, b).unwrap().date, "");
    }

    #[test]
    fn ambiguous_dates_and_disabled_setting_are_left_as_typed() {
        let (mut app, a) = app_with_person();
        for raw in ["2/3/1944", "spring 1920", "@#DJULIAN@ 1700", "1750/51"] {
            let mut data = app.doc.person(a).unwrap().data.clone();
            data.birth.clear();
            app.mutate(|d| d.update_person(a, data)).unwrap();
            type_into(&mut app, a, TextField::Birth, raw);
            app.end_text_edit_on_blur();
            assert_eq!(birth(&app, a), raw);
        }

        app.toggle_auto_format_places();
        type_into(&mut app, a, TextField::Death, "about 1920");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.person(a).unwrap().data.death, "about 1920");
    }

    #[test]
    fn save_new_and_close_format_the_focused_date_first() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::Birth, "1944-02-15");
        let path = temp_path("date-save");
        assert!(app.save_to(&path));
        let saved = lineage_core::load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(saved.person(a).unwrap().data.birth, "15 Feb 1944");
        assert!(!app.is_modified());
        assert_eq!(app.history.undo_len(), start + 1);

        type_into(&mut app, a, TextField::Death, "after 1910");
        app.request(PendingAction::New);
        assert_eq!(app.confirm_discard, Some(PendingAction::New));
        assert_eq!(app.doc.person(a).unwrap().data.death, "Aft 1910");
        app.confirm_discard = None;

        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        type_marriage(&mut app, a, TextField::MarriageDate(b), "before 1890");
        request_close(&mut app);
        assert_eq!(app.confirm_discard, Some(PendingAction::Quit));
        assert_eq!(app.doc.marriage(a, b).unwrap().date, "Bef 1890");
    }

    #[test]
    fn switching_fields_in_one_frame_keeps_the_formatted_date() {
        let (mut app, a) = app_with_person();
        type_into(&mut app, a, TextField::Birth, "feb 15 1944");
        // A copy taken before the date session was finished.
        let mut stale = app.doc.person(a).unwrap().data.clone();
        stale.birth_place.push('Y');
        app.edit_text(a, TextField::BirthPlace, stale);
        let data = &app.doc.person(a).unwrap().data;
        assert_eq!(data.birth, "15 Feb 1944", "formatted, not overwritten");
        assert_eq!(data.birth_place, "Y");

        // A partnership's date followed by its place.
        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        type_marriage(&mut app, a, TextField::MarriageDate(b), "~1900");
        let mut stale = app.doc.marriage(a, b).unwrap().clone();
        stale.place.push('E');
        app.edit_marriage(a, b, TextField::MarriagePlace(b), stale);
        let m = app.doc.marriage(a, b).unwrap();
        assert_eq!((m.date.as_str(), m.place.as_str()), ("Abt 1900", "E"));
    }

    #[test]
    fn date_popup_offers_both_readings_of_an_ambiguous_date() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::Birth, "2/3/1944");
        assert!(popup_rect(&ctx, TextField::Birth).is_some(), "popup shown");
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(birth(&app, a), "3 Feb 1944", "first: month/day (US)");

        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::Birth, "2/3/1944");
        press(&mut app, &ctx, Key::ArrowDown, Modifiers::NONE);
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(birth(&app, a), "2 Mar 1944", "second: day/month");
        assert_eq!(app.text_focus, Some((a, TextField::Birth)), "focus kept");
    }

    #[test]
    fn tab_accepts_a_qualifier_template_in_one_step() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::Death, "1920");
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_eq!(app.doc.person(a).unwrap().data.death, "Abt 1920");
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "typing + accept = one step"
        );
        app.undo();
        assert_eq!(app.doc.person(a).unwrap().data.death, "");
    }

    #[test]
    fn switching_fields_through_the_ui_formats_the_date_left() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::Birth, "circa 1850");
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        ctx.memory_mut(|m| m.request_focus(TextField::Notes.widget_id()));
        run_frame(&mut app, &ctx, vec![egui::Event::Text("n".into())]);
        run_frame(&mut app, &ctx, vec![]);
        let data = &app.doc.person(a).unwrap().data;
        assert_eq!(data.birth, "Abt 1850");
        assert_eq!(data.notes, "n");
    }

    // ----- typo tolerance ------------------------------------------------

    #[test]
    fn blur_keeps_misspelled_months_as_typed() {
        let (mut app, a) = app_with_person();
        for raw in [
            "Febuary 15, 1944",
            "Septmeber 6, 1977",
            "aril 1920",
            "Marc 1920",
            "abt Januray 1920",
        ] {
            let mut data = app.doc.person(a).unwrap().data.clone();
            data.birth.clear();
            app.mutate(|d| d.update_person(a, data)).unwrap();
            type_into(&mut app, a, TextField::Birth, raw);
            app.end_text_edit_on_blur();
            assert_eq!(birth(&app, a), raw, "never rewritten without a pick");
        }

        let b = app
            .mutate(|d| d.add_partner(a, PersonData::named("B")))
            .unwrap();
        type_marriage(&mut app, a, TextField::MarriageDate(b), "Febuary 1900");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.marriage(a, b).unwrap().date, "Febuary 1900");
        // Exact month names are still formatted on blur.
        type_into(&mut app, a, TextField::Death, "abt February 15, 1944");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.person(a).unwrap().data.death, "Abt 15 Feb 1944");
    }

    #[test]
    fn ambiguous_typos_and_disabled_setting_keep_dates_as_typed() {
        let (mut app, a) = app_with_person();
        for raw in [
            "Juny 1920",
            "Mary 1920",
            "Mai 1920",
            "junk 1920",
            "spring 1920",
            // Suggested, never rewritten on blur.
            "augusts 1920",
            "formed 1920",
            "abotu 1920",
            "Ebruary 15, 1944",
        ] {
            let mut data = app.doc.person(a).unwrap().data.clone();
            data.birth.clear();
            app.mutate(|d| d.update_person(a, data)).unwrap();
            type_into(&mut app, a, TextField::Birth, raw);
            app.end_text_edit_on_blur();
            assert_eq!(birth(&app, a), raw);
        }

        app.toggle_auto_format_places();
        type_into(&mut app, a, TextField::Death, "Febuary 15, 1944");
        app.end_text_edit_on_blur();
        assert_eq!(app.doc.person(a).unwrap().data.death, "Febuary 15, 1944");
    }

    #[test]
    fn date_popup_suggests_the_corrected_month() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::Birth, "Januray 1920");
        assert!(popup_rect(&ctx, TextField::Birth).is_some(), "popup shown");
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(birth(&app, a), "Jan 1920");

        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        let start = app.history.undo_len();
        typed_place(&mut app, &ctx, TextField::Birth, "Febuary 15, 1944");
        assert!(popup_rect(&ctx, TextField::Birth).is_some(), "popup shown");
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(birth(&app, a), "15 Feb 1944", "accepted from the popup");
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "typing + accept = one step"
        );
        app.undo();
        assert_eq!(birth(&app, a), "");

        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::Birth, "Septmeber 6, 1977");
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_eq!(birth(&app, a), "6 Sep 1977");

        // Every month or qualifier typo is offered, accepted only on request.
        for (raw, expected) in [
            ("aril 1920", "Apr 1920"),
            ("Marc 1920", "Mar 1920"),
            ("abotu Januray 1920", "Abt Jan 1920"),
            ("Ebruary 15, 1944", "15 Feb 1944"),
            ("augusts 1920", "Aug 1920"),
        ] {
            let (mut app, a) = app_with_person();
            let ctx = egui::Context::default();
            typed_place(&mut app, &ctx, TextField::Birth, raw);
            assert!(popup_rect(&ctx, TextField::Birth).is_some(), "{raw:?}");
            press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
            assert_eq!(birth(&app, a), expected, "{raw:?}");
        }
    }

    #[test]
    fn place_popup_tolerates_typos() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::BirthPlace, "Chicgao");
        assert!(
            popup_rect(&ctx, TextField::BirthPlace).is_some(),
            "popup shown"
        );
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(
            birth_place(&app, a),
            "Chicago, Cook County, Illinois, United States"
        );

        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::BirthPlace, "Springfeild, il");
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_eq!(
            birth_place(&app, a),
            "Springfield, Sangamon County, Illinois, United States"
        );

        // Fuzzy suggestions come straight from the core.
        assert_eq!(
            lineage_core::suggest_places("Illnois", &[], 1)[0].text,
            "Illinois, United States"
        );
        assert!(lineage_core::suggest_places("chix", &[], PLACE_SUGGESTION_LIMIT).is_empty());

        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::BirthPlace, "hicgao");
        press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
        assert_eq!(
            birth_place(&app, a),
            "Chicago, Cook County, Illinois, United States",
            "a mistyped first letter of a long word"
        );
    }

    // ----- backup recovery ----------------------------------------------

    /// A temp dir holding `family.lineage` saved twice by the app (so its
    /// backup holds `older`), then overwritten with garbage.
    fn damaged_tree_with_backup() -> (tempfile::TempDir, PathBuf, TreeDocument) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let (mut app, _) = app_with_person();
        assert!(app.save_to(&path));
        assert!(!lineage_core::backup_path(&path).exists(), "first save");
        let older = app.doc.clone();
        app.add_unconnected();
        assert!(app.save_to(&path));
        assert_eq!(lineage_core::load_backup(&path).unwrap(), older);
        std::fs::write(&path, "{ \"format\": \"lineage\", trunc").unwrap();
        (dir, path, older)
    }

    #[test]
    fn opening_a_damaged_tree_offers_its_backup_and_recovers_it() {
        let (_dir, path, older) = damaged_tree_with_backup();
        let mut app = LineageApp::new(None);
        app.open_path(&path);
        assert!(app.error.is_none(), "recovery is offered, not an error");
        let pending = app.confirm_recover.as_ref().expect("recovery offered");
        assert_eq!(pending.backup, lineage_core::backup_path(&path));
        assert!(pending.error.contains("invalid JSON"), "{}", pending.error);
        assert!(app.modal_open());
        assert_eq!(app.doc.len(), 0, "nothing opened yet");

        // Show the dialog for a frame, then accept it.
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.confirm_recover.is_some(), "dialog waits for a choice");
        app.recover_from_backup();
        assert!(app.confirm_recover.is_none());
        assert_eq!(app.doc, older);
        assert_eq!(app.path.as_deref(), Some(path.as_path()));
        assert!(app.is_modified(), "recovered tree must be saved");
        assert!(
            app.status
                .starts_with("Recovered family.lineage from backup family.lineage.bak"),
            "{}",
            app.status
        );
        assert!(
            std::fs::read_to_string(&path).unwrap().contains("trunc"),
            "recovery alone does not touch the file"
        );

        // Saving repairs the primary and keeps the good backup.
        assert!(app.save());
        assert_eq!(lineage_core::load(&path).unwrap(), older);
        assert_eq!(lineage_core::load_backup(&path).unwrap(), older);
        assert!(!app.is_modified());
    }

    #[test]
    fn declining_recovery_leaves_the_current_tree_open() {
        let (_dir, path, _) = damaged_tree_with_backup();
        let (mut app, id) = app_with_person();
        app.open_path(&path);
        assert!(app.confirm_recover.is_some());
        app.decline_recovery();
        assert!(app.confirm_recover.is_none());
        assert!(app.doc.person(id).is_some(), "previous tree kept");
        assert_eq!(app.path, None);
        assert_eq!(app.status, "Did not open family.lineage");
    }

    #[test]
    fn escape_cancels_the_recovery_dialog() {
        let (_dir, path, _) = damaged_tree_with_backup();
        let mut app = LineageApp::new(Some(path.clone()));
        assert!(
            app.confirm_recover.is_some(),
            "startup path offers recovery"
        );
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert!(app.confirm_recover.is_none());
        assert_eq!(app.doc.len(), 0);
    }

    #[test]
    fn opening_and_saving_a_v1_tree_upgrades_it_and_keeps_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.lineage");
        let v1 = r#"{"format":"lineage","version":1,"people":[{"id":1,"name":"A"}]}"#;
        std::fs::write(&path, v1).unwrap();
        let mut app = LineageApp::new(None);
        app.open_path(&path);
        assert!(app.error.is_none());
        assert!(app.confirm_recover.is_none());
        assert_eq!(app.doc.len(), 1);
        assert!(!app.is_modified(), "opening alone changes nothing");
        assert!(app.status.starts_with("Opened old.lineage (1 people)"));
        assert!(
            app.status.contains("version 1") && app.status.contains("old.lineage.v1.bak"),
            "{}",
            app.status
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), v1);

        assert!(app.save());
        assert!(
            app.status
                .starts_with("Saved old.lineage, upgraded from file format version 1"),
            "{}",
            app.status
        );
        assert!(
            app.status
                .ends_with("the original is kept as old.lineage.v1.bak"),
            "{}",
            app.status
        );
        let original = lineage_core::pre_migration_backup_path(&path, 1);
        assert_eq!(std::fs::read_to_string(original).unwrap(), v1);
        let (_, report) = lineage_core::load_with_report(&path).unwrap();
        assert!(!report.migrated());

        // Reopening the upgraded file is an ordinary open.
        app.open_path(&path);
        assert_eq!(app.status, "Opened old.lineage (1 people)");
        assert!(app.save());
        assert_eq!(app.status, "Saved old.lineage");
    }

    #[test]
    fn upgrade_messages_name_the_real_original_when_a_versioned_backup_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.lineage");
        let v1 = r#"{"format":"lineage","version":1,"people":[{"id":1,"name":"A"}]}"#;
        std::fs::write(&path, v1).unwrap();
        let versioned = lineage_core::pre_migration_backup_path(&path, 1);
        std::fs::write(&versioned, "an earlier original").unwrap();

        let mut app = LineageApp::new(None);
        app.open_path(&path);
        assert!(
            app.status.ends_with(
                "keeps the original as old.lineage.bak \
                 (the existing old.lineage.v1.bak is left unchanged)"
            ),
            "{}",
            app.status
        );

        assert!(app.save());
        assert_eq!(
            app.status,
            "Saved old.lineage, upgraded from file format version 1 to 2; the original is \
             kept as old.lineage.bak (the existing old.lineage.v1.bak was left unchanged)"
        );
        // The message is true: .bak holds this file's original, .v1.bak is untouched.
        let bak = lineage_core::backup_path(&path);
        assert_eq!(std::fs::read_to_string(bak).unwrap(), v1);
        assert_eq!(
            std::fs::read_to_string(&versioned).unwrap(),
            "an earlier original"
        );
    }

    #[test]
    fn a_newer_tree_is_refused_without_offering_an_older_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.lineage");
        let future = r#"{"format":"lineage","version":99}"#;
        std::fs::write(&path, future).unwrap();
        lineage_core::save(&TreeDocument::new(), &lineage_core::backup_path(&path)).unwrap();
        let (mut app, _) = app_with_person();
        app.open_path(&path);
        assert!(app.confirm_recover.is_none(), "no downgrade via the backup");
        let msg = app.error.take().unwrap();
        assert!(msg.contains("newer version of Lineage"), "{msg}");
        assert!(msg.contains("Update Lineage"), "{msg}");

        // Save As onto it is refused and leaves the file alone.
        assert!(!app.save_to(&path));
        let msg = app.error.take().unwrap();
        assert!(msg.starts_with("Could not save"), "{msg}");
        assert!(msg.contains("not downgraded"), "{msg}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
        assert!(app.is_modified(), "the unsaved tree stays unsaved");
    }

    #[test]
    fn damaged_tree_without_backup_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.lineage");
        std::fs::write(&path, "garbage").unwrap();
        let mut app = LineageApp::new(None);
        app.open_path(&path);
        assert!(app.confirm_recover.is_none());
        let msg = app.error.as_deref().unwrap();
        assert!(msg.starts_with("Could not open"), "{msg}");
    }

    // ----- relationship finder ------------------------------------------

    /// Grandma + Grandpa → Mom, Aunt; Mom + Dad → Kid; Aunt → Cousin;
    /// and Lone, who is linked to nobody.
    struct RelTree {
        doc: TreeDocument,
        grandma: PersonId,
        grandpa: PersonId,
        mom: PersonId,
        aunt: PersonId,
        kid: PersonId,
        cousin: PersonId,
        lone: PersonId,
    }

    fn relationship_tree() -> RelTree {
        let mut d = TreeDocument::new();
        let grandma = d.add_person(PersonData::named("Grandma")).unwrap();
        let grandpa = d
            .add_partner(grandma, PersonData::named("Grandpa"))
            .unwrap();
        let mom = d
            .add_child_with(grandma, Some(grandpa), PersonData::named("Mom"))
            .unwrap();
        let aunt = d
            .add_child_with(grandma, Some(grandpa), PersonData::named("Aunt"))
            .unwrap();
        let dad = d.add_partner(mom, PersonData::named("Dad")).unwrap();
        let kid = d
            .add_child_with(mom, Some(dad), PersonData::named("Kid"))
            .unwrap();
        let cousin = d
            .add_child_with(aunt, None, PersonData::named("Cousin"))
            .unwrap();
        let lone = d.add_person(PersonData::named("Lone")).unwrap();
        RelTree {
            doc: d,
            grandma,
            grandpa,
            mom,
            aunt,
            kid,
            cousin,
            lone,
        }
    }

    fn relationship_app() -> (LineageApp, RelTree, egui::Context) {
        let t = relationship_tree();
        let mut app = LineageApp::new(None);
        app.replace_document(t.doc.clone(), None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        (app, t, ctx)
    }

    fn relationship_headline(app: &LineageApp) -> Option<String> {
        match &app.relationship.as_ref()?.result.as_ref()?.1 {
            Ok(s) => Some(s.headline()),
            Err(_) => None,
        }
    }

    fn choose(app: &mut LineageApp, a: PersonId, b: PersonId) {
        app.apply_relationship_action(RelationshipAction::Set(RelationshipSlot::A, a));
        app.apply_relationship_action(RelationshipAction::Set(RelationshipSlot::B, b));
    }

    #[test]
    fn menu_find_relationship_opens_with_the_selection_as_person_a() {
        let (mut app, t, ctx) = relationship_app();
        app.selected = Some(t.kid);
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        let panel = app.relationship.as_ref().expect("window opens");
        assert_eq!((panel.a, panel.b), (Some(t.kid), None));
        assert!(panel.result.is_none());
        assert!(
            app.relationship_highlight().is_none(),
            "nothing to highlight yet"
        );

        // Re-opening keeps the window's choices.
        app.selected = Some(t.lone);
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        assert_eq!(app.relationship.as_ref().unwrap().a, Some(t.kid));

        app.apply_relationship_action(RelationshipAction::Set(RelationshipSlot::B, t.cousin));
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(relationship_headline(&app).as_deref(), Some("First cousin"));
        assert_eq!(app.doc, t.doc, "finding a relationship changes nothing");
        assert!(!app.is_modified());

        let h = app.relationship_highlight().expect("path highlighted");
        assert_eq!(
            h.people,
            BTreeSet::from([t.kid, t.mom, t.grandma, t.grandpa, t.aunt, t.cousin])
        );
        assert_eq!(
            h.parent_child,
            BTreeSet::from([
                (t.mom, t.kid),
                (t.grandma, t.mom),
                (t.grandma, t.aunt),
                (t.grandpa, t.mom),
                (t.grandpa, t.aunt),
                (t.aunt, t.cousin),
            ])
        );
        assert!(h.partners.is_empty());
    }

    #[test]
    fn use_selected_swap_and_clear() {
        let (mut app, t, ctx) = relationship_app();
        app.selected = None;
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        assert_eq!(app.relationship.as_ref().unwrap().a, None);
        choose(&mut app, t.grandma, t.kid);
        assert_eq!(relationship_headline(&app).as_deref(), Some("Grandchild"));

        app.apply_relationship_action(RelationshipAction::Swap);
        let panel = app.relationship.as_ref().unwrap();
        assert_eq!((panel.a, panel.b), (Some(t.kid), Some(t.grandma)));
        assert_eq!(relationship_headline(&app).as_deref(), Some("Grandparent"));

        // Choosing a person who no longer exists is ignored.
        app.apply_relationship_action(RelationshipAction::Set(RelationshipSlot::A, PersonId(9999)));
        assert_eq!(app.relationship.as_ref().unwrap().a, Some(t.kid));

        app.apply_relationship_action(RelationshipAction::Clear);
        let panel = app.relationship.as_ref().unwrap();
        assert_eq!((panel.a, panel.b), (None, None));
        assert!(app.relationship_highlight().is_none());
    }

    #[test]
    fn same_person_and_unrelated_people_are_reported() {
        let (mut app, t, ctx) = relationship_app();
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        choose(&mut app, t.kid, t.kid);
        let result = &app
            .relationship
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .1;
        assert_eq!(result, &Err(TreeError::SelfLink));
        assert!(app.relationship_highlight().is_none());
        run_frame(&mut app, &ctx, vec![]);

        choose(&mut app, t.kid, t.lone);
        assert_eq!(
            relationship_headline(&app).as_deref(),
            Some("No recorded relationship")
        );
        assert!(app.relationship_highlight().is_none());
        run_frame(&mut app, &ctx, vec![]);
    }

    #[test]
    fn choosing_another_path_moves_the_highlight() {
        let (mut app, t, ctx) = relationship_app();
        // The first cousins become partners: two relationships.
        app.link_existing(t.kid, t.cousin, LinkKind::Partner);
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        choose(&mut app, t.kid, t.cousin);
        assert_eq!(
            relationship_headline(&app).as_deref(),
            Some("Partner; First cousin")
        );
        let h = app.relationship_highlight().unwrap();
        assert_eq!(h.people, BTreeSet::from([t.kid, t.cousin]));
        assert_eq!(
            h.partners,
            BTreeSet::from([(t.kid.min(t.cousin), t.kid.max(t.cousin))])
        );

        app.apply_relationship_action(RelationshipAction::Choose(1));
        let h = app.relationship_highlight().unwrap();
        assert!(h.people.contains(&t.grandma));
        assert!(h.partners.is_empty());
        app.apply_relationship_action(RelationshipAction::Choose(7));
        assert_eq!(
            app.relationship.as_ref().unwrap().active,
            1,
            "out of range ignored"
        );
        run_frame(&mut app, &ctx, vec![]);

        // Undoing the partnership recomputes; the active index is clamped.
        app.undo();
        assert!(
            app.active_relationship_path().is_none(),
            "a stale result is never highlighted"
        );
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(relationship_headline(&app).as_deref(), Some("First cousin"));
        assert_eq!(app.relationship.as_ref().unwrap().active, 0);
        assert!(app.relationship_highlight().is_some());
    }

    #[test]
    fn tree_changes_update_or_clear_the_highlight() {
        let (mut app, t, ctx) = relationship_app();
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        choose(&mut app, t.kid, t.cousin);
        assert!(app.relationship_highlight().is_some());

        // Unlinking the cousin from the aunt leaves no relationship.
        app.unlink(t.aunt, t.cousin, LinkKind::Child);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            relationship_headline(&app).as_deref(),
            Some("No recorded relationship")
        );
        assert!(app.relationship_highlight().is_none());
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(relationship_headline(&app).as_deref(), Some("First cousin"));

        // Deleting a chosen person forgets them.
        app.delete(t.cousin);
        run_frame(&mut app, &ctx, vec![]);
        let panel = app.relationship.as_ref().unwrap();
        assert_eq!((panel.a, panel.b), (Some(t.kid), None));
        assert!(panel.result.is_none());
        assert!(app.relationship_highlight().is_none());

        // Replacing the tree forgets both: its ids name other people.
        app.apply_relationship_action(RelationshipAction::Set(RelationshipSlot::B, t.aunt));
        assert!(app.relationship_highlight().is_some());
        app.replace_document(relationship_tree().doc, None);
        let panel = app.relationship.as_ref().expect("window stays open");
        assert_eq!((panel.a, panel.b), (None, None));
        assert!(app.relationship_highlight().is_none());

        // Closing the window removes the highlight.
        choose(&mut app, t.kid, t.aunt);
        app.apply_relationship_action(RelationshipAction::FitPath);
        assert!(app.relationship_highlight().is_some());
        app.close_relationship_finder();
        assert!(app.relationship.is_none());
        assert!(!app.fit_path_requested);
        assert!(app.relationship_highlight().is_none());
        run_frame(&mut app, &ctx, vec![]);
    }

    #[test]
    fn path_connectors_run_from_partnered_parents_to_the_child() {
        let (mut app, t, ctx) = relationship_app();
        run_frame(&mut app, &ctx, vec![]);
        let layout = &app.layout;
        // Mom and Dad are partners on one row: Kid's junction has one
        // midpoint drop on their partner connector.
        let j = layout
            .junctions
            .iter()
            .find(|j| j.children.contains(&t.kid))
            .unwrap();
        assert_eq!(j.parents.len(), 2);
        assert_eq!(j.drops.len(), 1, "shared couple drop");
        let drop = j.drops[0];
        let mom = layout.rect(t.mom).unwrap();
        let kid = layout.rect(t.kid).unwrap();
        let segs = path_junction_segments(layout, j, &BTreeSet::from([(t.mom, t.kid)]));
        let edge = if mom.center().0 <= drop.0 {
            mom.right()
        } else {
            mom.x
        };
        let (kx, by) = (kid.center().0, j.bus_y);
        assert_eq!(
            segs,
            vec![
                [(edge, drop.1), drop],
                [drop, (drop.0, by)],
                [(drop.0, by), (kx, by)],
                [(kx, by), (kx, kid.y)],
            ]
        );
        // The card-to-midpoint piece lies on the partner connector.
        assert_eq!(drop.1, mom.center().1);
        assert!(
            (edge == mom.right() && drop.0 >= mom.right()) || (edge == mom.x && drop.0 <= mom.x),
            "starts at the card edge facing the midpoint"
        );

        // Links not on the path draw nothing.
        let none = path_junction_segments(layout, j, &BTreeSet::from([(t.grandma, t.kid)]));
        assert!(none.is_empty());

        // A single parent drops from its own card bottom.
        let j = layout
            .junctions
            .iter()
            .find(|j| j.children.contains(&t.cousin))
            .unwrap();
        let aunt = layout.rect(t.aunt).unwrap();
        let segs = path_junction_segments(layout, j, &BTreeSet::from([(t.aunt, t.cousin)]));
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0][0], (aunt.center().0, aunt.bottom()));
    }

    #[test]
    fn fit_path_frames_the_highlighted_people() {
        let (mut app, t, ctx) = relationship_app();
        dispatch_frame(&mut app, &ctx, MenuAction::FindRelationship);
        choose(&mut app, t.kid, t.cousin);
        app.camera.zoom = 0.02;
        app.camera.center = pos2(50_000.0, -50_000.0);
        app.apply_relationship_action(RelationshipAction::FitPath);
        assert!(app.fit_path_requested);
        run_frame(&mut app, &ctx, vec![]);
        assert!(!app.fit_path_requested, "handled once");
        assert!(app.camera.zoom > 0.1, "zoomed in to the path");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(1200.0, 800.0));
        for id in app.relationship_highlight().unwrap().people {
            let r = app.layout.rect(id).unwrap();
            let on_screen = app.camera.rect_to_screen(canvas, r);
            assert!(
                screen.expand(1.0).intersects(on_screen),
                "{id} is in view after Fit Path"
            );
        }
        // Without a path, Fit Path does nothing.
        let camera = app.camera;
        app.apply_relationship_action(RelationshipAction::Clear);
        app.fit_path_requested = true;
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.camera, camera);
        assert!(!app.fit_path_requested);
    }

    #[test]
    fn relationship_filter_lists_matches() {
        let (app, t, _) = relationship_app();
        let (hits, total) = app.relationship_matches("cous");
        assert_eq!(hits, vec![t.cousin]);
        assert_eq!(total, 1);
        let (hits, total) = app.relationship_matches("  ");
        assert!(hits.is_empty());
        assert_eq!(total, 0);

        let mut d = TreeDocument::new();
        for i in 0..(PICKER_LIMIT + 3) {
            d.add_person(PersonData::named(format!("Smith {i}")))
                .unwrap();
        }
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let (hits, total) = app.relationship_matches("smith");
        assert_eq!(hits.len(), PICKER_LIMIT);
        assert_eq!(total, PICKER_LIMIT + 3);
    }

    #[test]
    fn relationship_window_renders_with_filters_and_toolbar_button() {
        let (mut app, t, ctx) = relationship_app();
        app.open_relationship_finder();
        if let Some(panel) = &mut app.relationship {
            panel.query_a = "a".into();
            panel.query_b = "nobody-matches".into();
        }
        for _ in 0..2 {
            run_frame(&mut app, &ctx, vec![]);
        }
        choose(&mut app, t.cousin, t.grandpa);
        for _ in 0..2 {
            run_frame(&mut app, &ctx, vec![]);
        }
        assert_eq!(relationship_headline(&app).as_deref(), Some("Grandparent"));
        let panel = app.relationship.as_ref().unwrap();
        assert!(panel.query_a.is_empty(), "choosing clears the filter");
        assert!(panel.query_b.is_empty());
        // Dark theme draws the highlight too.
        app.set_theme(Theme::Dark);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.relationship.is_some());
    }

    #[test]
    fn about_dialog_shows_the_release_version() {
        // The About dialog and GEDCOM HEAD.SOUR.VERS show APP_VERSION: the
        // tag version in tagged release builds, else the crate version.
        match option_env!("LINEAGE_RELEASE_VERSION").filter(|v| !v.is_empty()) {
            Some(release) => assert_eq!(lineage_core::APP_VERSION, release),
            None => {
                assert_eq!(lineage_core::APP_VERSION, env!("CARGO_PKG_VERSION"));
                assert_eq!(lineage_core::APP_VERSION, "0.5.1-alpha");
            }
        }
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::About);
        assert!(app.show_about);
    }

    #[test]
    fn display_file_uses_file_name() {
        assert_eq!(
            display_file(Path::new("/a/b/family.lineage")),
            "family.lineage"
        );
    }

    // ----- ribbon ----------------------------------------------------------

    /// Presses and releases the primary button at `at`, one frame each.
    fn click_at(app: &mut LineageApp, ctx: &egui::Context, at: Pos2) {
        run_frame(app, ctx, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            run_frame(
                app,
                ctx,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        run_frame(app, ctx, vec![egui::Event::PointerGone]);
    }

    fn tab_rect(app: &LineageApp, tab: RibbonTab) -> Rect {
        app.ribbon_layout
            .tabs
            .iter()
            .find(|(t, _)| *t == tab)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("{tab:?} tab drawn"))
    }

    fn click_tab(app: &mut LineageApp, ctx: &egui::Context, tab: RibbonTab) {
        let at = tab_rect(app, tab).center();
        click_at(app, ctx, at);
    }

    fn click_collapse(app: &mut LineageApp, ctx: &egui::Context) {
        let at = app
            .ribbon_layout
            .collapse
            .expect("collapse button")
            .center();
        click_at(app, ctx, at);
    }

    fn item_rect(app: &LineageApp, label: &str) -> Option<Rect> {
        app.ribbon_layout
            .items
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, r)| *r)
    }

    fn group_labels(app: &LineageApp) -> Vec<&'static str> {
        app.ribbon_layout.groups.iter().map(|(l, _)| *l).collect()
    }

    fn item_labels(app: &LineageApp) -> Vec<String> {
        app.ribbon_layout
            .items
            .iter()
            .map(|(l, _)| l.clone())
            .collect()
    }

    #[test]
    fn ribbon_state_switches_tabs_and_toggles_collapse() {
        let mut r = Ribbon::default();
        assert_eq!(r.tab, RibbonTab::Home, "Home is the default tab");
        assert!(r.body_visible(), "starts expanded");
        r.click_tab(RibbonTab::Data);
        assert_eq!((r.tab, r.body_visible()), (RibbonTab::Data, true));
        r.click_tab(RibbonTab::Data);
        assert_eq!((r.tab, r.body_visible()), (RibbonTab::Data, false));
        r.click_tab(RibbonTab::Data);
        assert!(r.body_visible(), "active tab again expands");
        r.toggle_collapsed();
        assert!(!r.body_visible());
        r.click_tab(RibbonTab::View);
        assert_eq!(
            (r.tab, r.body_visible()),
            (RibbonTab::View, true),
            "another tab expands a collapsed ribbon"
        );
        r.toggle_collapsed();
        r.toggle_collapsed();
        assert!(r.body_visible());
    }

    /// Expected ribbon groups of one tab: (group label, button labels).
    type TabSpec = (
        RibbonTab,
        &'static [(&'static str, &'static [&'static str])],
    );

    #[test]
    fn ribbon_tabs_hold_the_specified_groups() {
        let spec: [TabSpec; 4] = [
            (
                RibbonTab::Home,
                &[
                    ("File", &["New", "Open…", "Save", "Save As…"]),
                    ("Edit", &["Undo", "Redo", "+ Person"]),
                    ("Navigate", &["Fit All", "Go to Home", "−", "100%", "+"]),
                ],
            ),
            (
                RibbonTab::Explore,
                &[
                    ("Analyze", &["Find Relationship…", "Find Duplicates…"]),
                    (
                        "Focus",
                        &[
                            "Whole Tree",
                            "Ancestors",
                            "Descendants",
                            "Lineage",
                            "Expand All",
                        ],
                    ),
                    ("Dynasty", &["Succession", "House Filter"]),
                    ("Overview", &["Minimap", "Timeline…"]),
                ],
            ),
            (
                RibbonTab::Data,
                &[
                    ("GEDCOM", &["Import GEDCOM…", "Export GEDCOM…"]),
                    ("Export", &["Export Image / PDF…", "Private Copy…"]),
                    ("Quality", &["Validate Tree…"]),
                ],
            ),
            (
                RibbonTab::View,
                &[
                    ("Appearance", &["Dark Theme"]),
                    ("Preferences", &["Settings…", "Modules…", "Data Packs…"]),
                ],
            ),
        ];
        assert_eq!(
            RibbonTab::ALL.map(RibbonTab::label),
            ["Home", "Explore", "Data", "View"]
        );
        for (tab, groups) in spec {
            let got: Vec<(&str, Vec<String>)> = tab
                .groups()
                .iter()
                .map(|g| {
                    let items = g
                        .items
                        .iter()
                        .map(|&i| ribbon_item_label(i, Theme::Light, 1.0))
                        .collect();
                    (g.label, items)
                })
                .collect();
            let want: Vec<(&str, Vec<String>)> = groups
                .iter()
                .map(|(l, items)| (*l, items.iter().map(|s| s.to_string()).collect()))
                .collect();
            assert_eq!(got, want, "{tab:?}");
        }
        // Every plain button names a tooltip.
        for tab in RibbonTab::ALL {
            for g in tab.groups() {
                for &item in g.items {
                    if let RibbonItem::Action(a) = item {
                        assert!(!ribbon_action_hint(a, Theme::Light).is_empty(), "{a:?}");
                    }
                }
            }
        }
        assert_eq!(
            ribbon_item_label(
                RibbonItem::Action(MenuAction::ToggleTheme),
                Theme::Dark,
                1.0
            ),
            "Light Theme"
        );
        assert_eq!(
            ribbon_item_label(RibbonItem::ZoomLevel, Theme::Light, 1.5),
            "150%"
        );
    }

    #[test]
    fn clicking_tabs_switches_the_ribbon_body() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(group_labels(&app), ["File", "Edit", "Navigate"]);
        assert!(app.ribbon_layout.body.is_some());

        click_tab(&mut app, &ctx, RibbonTab::Explore);
        assert_eq!(app.ribbon.tab, RibbonTab::Explore);
        assert_eq!(
            group_labels(&app),
            ["Analyze", "Focus", "Overview"],
            "Dynasty is an opt-in module"
        );
        assert_eq!(
            item_labels(&app),
            [
                "Find Relationship…",
                "Find Duplicates…",
                "Whole Tree",
                "Ancestors",
                "Descendants",
                "Lineage",
                "Expand All",
                "Minimap",
                "Timeline…"
            ]
        );
        app.set_module_enabled(dynasty::ID, true);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            group_labels(&app),
            ["Analyze", "Focus", "Dynasty", "Overview"]
        );

        click_tab(&mut app, &ctx, RibbonTab::Data);
        assert_eq!(group_labels(&app), ["GEDCOM", "Export", "Quality"]);

        click_tab(&mut app, &ctx, RibbonTab::View);
        assert_eq!(group_labels(&app), ["Appearance", "Preferences"]);
        assert_eq!(
            item_labels(&app),
            ["Dark Theme", "Settings…", "Modules…", "Data Packs…"]
        );

        click_tab(&mut app, &ctx, RibbonTab::Home);
        assert_eq!(group_labels(&app), ["File", "Edit", "Navigate"]);
        assert!(app.ribbon.body_visible());
    }

    #[test]
    fn ribbon_groups_sit_side_by_side_with_labels_below_buttons() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let groups = app.ribbon_layout.groups.clone();
        for pair in groups.windows(2) {
            assert!(
                pair[0].1.right() < pair[1].1.left(),
                "{} left of {}",
                pair[0].0,
                pair[1].0
            );
        }
        let body = app.ribbon_layout.body.unwrap();
        let bar = tab_rect(&app, RibbonTab::Home);
        assert!(bar.bottom() <= body.top() + 4.0, "tab bar above the body");
        for (_, r) in &app.ribbon_layout.items {
            assert!(body.contains_rect(*r), "buttons inside the body");
        }
        // The ribbon is one row of groups, far shorter than the old
        // wrapping toolbar could grow.
        assert!(body.height() < 80.0, "body is compact: {}", body.height());
    }

    #[test]
    fn active_tab_and_collapse_button_toggle_the_body() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let expanded_canvas_top = app.ribbon_layout.body.unwrap().bottom();

        click_tab(&mut app, &ctx, RibbonTab::Home);
        assert!(!app.ribbon.body_visible(), "active tab collapses");
        assert!(app.ribbon_layout.body.is_none());
        assert!(app.ribbon_layout.groups.is_empty());
        assert_eq!(app.ribbon.tab, RibbonTab::Home, "tab kept");

        click_tab(&mut app, &ctx, RibbonTab::Home);
        assert!(app.ribbon.body_visible(), "active tab expands");

        click_collapse(&mut app, &ctx);
        assert!(!app.ribbon.body_visible(), "collapse button collapses");
        assert!(app.ribbon_layout.body.is_none());
        let bar_bottom = tab_rect(&app, RibbonTab::Home).bottom();
        assert!(
            bar_bottom < expanded_canvas_top,
            "collapsed ribbon is shorter"
        );

        click_collapse(&mut app, &ctx);
        assert!(app.ribbon.body_visible(), "expand button expands");
        assert_eq!(group_labels(&app), ["File", "Edit", "Navigate"]);

        click_collapse(&mut app, &ctx);
        click_tab(&mut app, &ctx, RibbonTab::Explore);
        assert!(app.ribbon.body_visible(), "another tab expands");
        assert_eq!(group_labels(&app), ["Analyze", "Focus", "Overview"]);
    }

    #[test]
    fn search_stays_visible_and_usable_while_collapsed() {
        let mut d = TreeDocument::new();
        d.add_person(PersonData::named("Ada Lovelace")).unwrap();
        d.add_person(PersonData::named("Charles Babbage")).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let expanded = app.ribbon_layout.search.expect("search drawn");

        app.ribbon.collapsed = true;
        run_frame(&mut app, &ctx, vec![]);
        let collapsed = app.ribbon_layout.search.expect("search drawn collapsed");
        assert!(app.ribbon_layout.collapse.is_some(), "expand button drawn");
        assert_eq!(collapsed, expanded, "search keeps its place in the tab bar");
        let screen = ctx.content_rect();
        assert!(screen.contains_rect(collapsed), "search on screen");
        let last_tab = tab_rect(&app, RibbonTab::View);
        assert!(collapsed.left() > last_tab.right(), "right of the tabs");

        press(&mut app, &ctx, Key::F, Modifiers::COMMAND);
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            ctx.memory(|m| m.has_focus(search_id())),
            "Cmd+F focuses search"
        );
        run_frame(&mut app, &ctx, vec![egui::Event::Text("babb".into())]);
        assert_eq!(app.search, "babb");
        assert_eq!(app.search_results.len(), 1);
        assert_eq!(app.selected, Some(app.search_results[0]));
        assert!(!app.ribbon.body_visible(), "searching leaves it collapsed");
    }

    #[test]
    fn search_field_is_wide_enough_for_its_hint() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let field = app.ribbon_layout.search.unwrap();
        let style = ctx.global_style();
        let font = egui::TextStyle::Body.resolve(&style);
        let hint = ctx.fonts_mut(|f| {
            f.layout_no_wrap(SEARCH_HINT.into(), font, Color32::GRAY)
                .size()
                .x
        });
        let margins = style.spacing.button_padding.x * 2.0 + 8.0;
        assert!(
            field.width() >= hint + margins,
            "field {} fits hint {hint}",
            field.width()
        );
    }

    #[test]
    fn ribbon_text_renders_with_the_bundled_fonts() {
        // Tab, group and button labels must not depend on platform font
        // fallback (the collapse chevron is painted, not a glyph).
        let ctx = egui::Context::default();
        run_frame(&mut LineageApp::new(None), &ctx, vec![]);
        let font = FontId::proportional(14.0);
        let mut texts: Vec<String> = vec![SEARCH_HINT.into()];
        for tab in RibbonTab::ALL {
            texts.push(tab.label().into());
            for g in tab.groups() {
                texts.push(g.label.into());
                for &item in g.items {
                    for theme in [Theme::Light, Theme::Dark] {
                        texts.push(ribbon_item_label(item, theme, 1.0));
                    }
                }
            }
        }
        for text in texts {
            assert!(ctx.fonts_mut(|f| f.has_glyphs(&font, &text)), "{text}");
        }
    }

    #[test]
    fn ribbon_buttons_run_their_commands() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        assert!(item_rect(&app, "Undo").is_some());

        let add = item_rect(&app, "+ Person").unwrap().center();
        click_at(&mut app, &ctx, add);
        assert_eq!(app.doc.len(), 1, "+ Person adds someone");
        let undo = item_rect(&app, "Undo").unwrap().center();
        click_at(&mut app, &ctx, undo);
        assert_eq!(app.doc.len(), 0, "Undo undoes it");
        let redo = item_rect(&app, "Redo").unwrap().center();
        click_at(&mut app, &ctx, redo);
        assert_eq!(app.doc.len(), 1, "Redo redoes it");

        app.camera.zoom = 2.0;
        run_frame(&mut app, &ctx, vec![]);
        let reset = item_rect(&app, "200%").expect("zoom shown").center();
        click_at(&mut app, &ctx, reset);
        assert!((app.camera.zoom - 1.0).abs() < 1e-3, "100% resets zoom");
        let zoom_in = item_rect(&app, "+").unwrap().center();
        click_at(&mut app, &ctx, zoom_in);
        assert!((app.camera.zoom - KEY_ZOOM_STEP).abs() < 1e-3, "+ zooms in");

        click_tab(&mut app, &ctx, RibbonTab::Explore);
        let find = item_rect(&app, "Find Relationship…").unwrap().center();
        click_at(&mut app, &ctx, find);
        assert!(app.relationship.is_some(), "opens the relationship finder");
        app.close_relationship_finder();

        click_tab(&mut app, &ctx, RibbonTab::View);
        let theme = item_rect(&app, "Dark Theme").unwrap().center();
        click_at(&mut app, &ctx, theme);
        assert_eq!(app.theme, Theme::Dark);
        assert!(item_rect(&app, "Light Theme").is_some(), "label follows");
    }

    #[test]
    fn ribbon_commands_pause_while_a_modal_is_open() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        app.add_unconnected();
        run_frame(&mut app, &ctx, vec![]);
        app.show_about = true;
        assert!(app.modal_open());
        for action in [
            MenuAction::Undo,
            MenuAction::ToggleTheme,
            MenuAction::FindDuplicates,
        ] {
            app.ribbon_action(&ctx, action);
        }
        assert_eq!(app.doc.len(), 1, "undo paused");
        assert_eq!(app.theme, Theme::Light, "theme paused");
        assert!(app.duplicates.is_none(), "scan paused");
        app.show_about = false;
        app.ribbon_action(&ctx, MenuAction::Undo);
        assert_eq!(app.doc.len(), 0);
    }

    #[test]
    fn ribbon_is_readable_in_light_and_dark_themes() {
        use crate::theme::contrast;
        for theme in [Theme::Light, Theme::Dark] {
            let p = theme.palette();
            let name = theme.label();
            for (bg, where_) in [(p.ribbon_body, "body"), (p.ribbon_bar, "tab bar")] {
                assert!(
                    contrast(p.text, bg) >= 7.0,
                    "{name}: active tab on {where_}"
                );
                assert!(
                    contrast(p.ribbon_label, bg) >= 4.5,
                    "{name}: group labels / inactive tabs on {where_}"
                );
                assert!(
                    contrast(p.ribbon_accent, bg) >= 3.0,
                    "{name}: accent on {where_}"
                );
                assert!(
                    contrast(p.ribbon_divider, bg) >= 1.2,
                    "{name}: dividers visible on {where_}"
                );
                assert!(
                    contrast(p.ribbon_divider, bg) < 3.0,
                    "{name}: dividers stay subtle on {where_}"
                );
            }
            assert_ne!(p.ribbon_bar, p.ribbon_body, "{name}: body stands out");

            // egui's own button text, in this theme, on the ribbon body.
            let mut app = LineageApp::new(None);
            app.set_theme(theme);
            let ctx = egui::Context::default();
            run_frame(&mut app, &ctx, vec![]);
            run_frame(&mut app, &ctx, vec![]);
            let visuals = ctx.global_style().visuals.clone();
            assert_eq!(
                visuals.dark_mode,
                theme == Theme::Dark,
                "{name}: egui theme"
            );
            let w = &visuals.widgets;
            for (fill, what) in [
                (w.inactive.weak_bg_fill, "button"),
                (w.hovered.weak_bg_fill, "hovered button"),
            ] {
                let text = if what == "button" {
                    w.inactive.text_color()
                } else {
                    w.hovered.text_color()
                };
                assert!(contrast(text, fill) >= 4.5, "{name}: {what} text");
            }
            assert!(
                contrast(w.inactive.text_color(), p.ribbon_body) >= 4.5,
                "{name}: button text on ribbon body"
            );
            assert!(
                contrast(w.noninteractive.text_color(), p.ribbon_bar) >= 4.5,
                "{name}: search match count on tab bar"
            );
            assert!(app.ribbon_layout.body.is_some(), "{name}: ribbon drawn");
        }
    }

    // ----- ribbon at the minimum window width -------------------------------

    /// The window's minimum inner size (see `main.rs`).
    const NARROW: egui::Vec2 = vec2(640.0, 400.0);

    /// One frame at [`NARROW`], with time moving on so that smoothed
    /// wheel scrolling settles.
    fn narrow_frame(app: &mut LineageApp, ctx: &egui::Context, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, NARROW)),
            time: Some(ctx.input(|i| i.time) + 0.05),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
        out.textures_delta.clear();
    }

    fn narrow_click(app: &mut LineageApp, ctx: &egui::Context, at: Pos2) {
        narrow_frame(app, ctx, vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            narrow_frame(
                app,
                ctx,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        narrow_frame(app, ctx, vec![egui::Event::PointerGone]);
    }

    /// Scrolls the ribbon body sideways with the mouse wheel / trackpad
    /// until `label` is fully inside its visible part; returns its rect.
    fn scroll_ribbon_to(app: &mut LineageApp, ctx: &egui::Context, label: &str) -> Rect {
        for _ in 0..200 {
            let view = app
                .ribbon_layout
                .body_scroll
                .expect("body scrolls")
                .viewport;
            let r = item_rect(app, label).unwrap_or_else(|| panic!("{label} drawn"));
            // Half a point of slack for egui's pixel rounding of widget rects.
            if view.expand(0.5).contains_rect(r) {
                return r;
            }
            let dx = if r.right() > view.right() {
                -20.0
            } else {
                20.0
            };
            let at = view.center();
            narrow_frame(
                app,
                ctx,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(dx, 0.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        panic!("could not scroll {label} into view");
    }

    #[test]
    fn ribbon_body_does_not_scroll_at_normal_width() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let scroll = app.ribbon_layout.body_scroll.unwrap();
        assert!(
            scroll.content_width <= scroll.viewport.width(),
            "Home fits in one clean row at 1200px"
        );
        assert_eq!(scroll.offset, 0.0);
        for (label, r) in &app.ribbon_layout.items {
            assert!(scroll.viewport.contains_rect(*r), "{label} visible");
        }
        let field = app.ribbon_layout.search.unwrap();
        assert!(field.width() >= SEARCH_WIDTH, "full-width search normally");
    }

    #[test]
    fn every_home_command_is_reachable_at_the_minimum_width() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        let scroll = app.ribbon_layout.body_scroll.unwrap();
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        assert!(window.contains_rect(scroll.viewport), "body inside window");
        assert!(
            scroll.content_width > scroll.viewport.width(),
            "Home overflows 640px, so the body scrolls"
        );
        let labels: Vec<String> = HOME_GROUPS
            .iter()
            .flat_map(|g| g.items.iter())
            .map(|&i| ribbon_item_label(i, app.theme, app.camera.zoom))
            .collect();
        for label in labels.iter().rev().chain(labels.iter()) {
            let r = scroll_ribbon_to(&mut app, &ctx, label);
            assert!(
                window.contains_rect(r),
                "{label} reachable in the 640px window"
            );
        }
        // The last command really works once scrolled to.
        let zoom = app.camera.zoom;
        let plus = scroll_ribbon_to(&mut app, &ctx, "+");
        narrow_click(&mut app, &ctx, plus.center());
        assert!(
            (app.camera.zoom - zoom * KEY_ZOOM_STEP).abs() < 1e-3,
            "+ clicked after scrolling"
        );
        // Group labels scroll with their groups and stay in order.
        assert_eq!(group_labels(&app), ["File", "Edit", "Navigate"]);
    }

    #[test]
    fn tab_bar_fits_the_minimum_width_with_search_results() {
        let mut d = TreeDocument::new();
        for i in 0..120 {
            d.add_person(PersonData::named(format!("Smith {i}")))
                .unwrap();
        }
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        for collapsed in [false, true] {
            app.ribbon.collapsed = collapsed;
            app.search = "smith".into();
            app.refresh_search();
            app.search_index = 98; // "99 of 120": the widest count label
            for _ in 0..2 {
                narrow_frame(&mut app, &ctx, vec![]);
            }
            let field = app.ribbon_layout.search.unwrap();
            let collapse = app.ribbon_layout.collapse.unwrap();
            let last_tab = tab_rect(&app, RibbonTab::View);
            assert!(window.contains_rect(field), "search inside 640px");
            assert!(window.contains_rect(collapse), "chevron inside 640px");
            assert!(field.width() >= SEARCH_MIN_WIDTH, "search stays usable");
            assert!(field.left() > last_tab.right(), "search clears the tabs");
            assert!(field.right() < collapse.left(), "search left of chevron");
            assert_eq!(app.search_results.len(), 120);

            // Match navigation buttons are on screen and work.
            let before = app.search_index;
            let nav = ribbon_nav_rects(&app);
            assert_eq!(nav.len(), 2, "prev / next drawn");
            for r in &nav {
                assert!(window.contains_rect(*r), "nav inside 640px");
                assert!(r.left() >= field.right(), "nav right of search");
                assert!(r.right() <= collapse.left(), "nav left of chevron");
            }
            let next = nav[0];
            narrow_click(&mut app, &ctx, next.center());
            assert_eq!(app.search_index, before + 1, "next match");
            let collapse = app.ribbon_layout.collapse.unwrap();
            narrow_click(&mut app, &ctx, collapse.center());
            assert_eq!(app.ribbon.collapsed, !collapsed, "chevron still clicks");
        }
        // With no query the hint shows and the field is back to full size.
        app.search.clear();
        app.refresh_search();
        for _ in 0..2 {
            narrow_frame(&mut app, &ctx, vec![]);
        }
        let field = app.ribbon_layout.search.unwrap();
        assert!(field.width() >= SEARCH_WIDTH, "hint fits at 640px");
        assert!(window.contains_rect(field));
    }

    fn ribbon_nav_rects(app: &LineageApp) -> Vec<Rect> {
        app.ribbon_layout.search_nav.clone()
    }

    // ----- ribbon polish: spacing, full width, icons -------------------------

    /// One frame at `width` × 800, time moving on.
    fn sized_frame(app: &mut LineageApp, ctx: &egui::Context, width: f32) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0))),
            time: Some(ctx.input(|i| i.time) + 0.05),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
        out.textures_delta.clear();
    }

    #[test]
    fn group_labels_sit_clear_below_the_buttons() {
        for width in [1200.0, NARROW.x] {
            for tab in RibbonTab::ALL {
                let mut app = LineageApp::new(None);
                app.ribbon.tab = tab;
                let ctx = egui::Context::default();
                for _ in 0..2 {
                    sized_frame(&mut app, &ctx, width);
                }
                let l = &app.ribbon_layout;
                let body = l.body.expect("body drawn");
                assert_eq!(
                    l.group_labels.len(),
                    tab.visible_groups(&app.modules).len(),
                    "{tab:?}"
                );
                for ((name, group), (label_name, label)) in l.groups.iter().zip(&l.group_labels) {
                    assert_eq!(name, label_name);
                    let buttons: Vec<Rect> = l
                        .items
                        .iter()
                        .map(|(_, r)| *r)
                        .filter(|r| group.x_range().contains(r.center().x))
                        .collect();
                    assert!(!buttons.is_empty(), "{tab:?}/{name} has buttons");
                    let lowest = buttons.iter().map(|r| r.bottom()).fold(f32::MIN, f32::max);
                    assert!(
                        label.top() - lowest >= 6.0,
                        "{tab:?}/{name} at {width}: gap {} under the buttons",
                        label.top() - lowest
                    );
                    assert!(
                        (label.center().x - group.center().x).abs() <= 1.0,
                        "{tab:?}/{name}: caption centred under its group"
                    );
                    assert!(label.bottom() <= body.bottom(), "{name}: caption in body");
                    for b in &buttons {
                        assert!(b.top() >= body.top(), "{name}: buttons in body");
                    }
                }
                // Clean vertical dividers between neighbouring groups,
                // running the height of buttons and captions.
                assert_eq!(l.dividers.len(), l.groups.len().saturating_sub(1));
                for (d, pair) in l.dividers.iter().zip(l.groups.windows(2)) {
                    assert!(pair[0].1.right() <= d.left() + 0.5, "divider after group");
                    assert!(d.right() <= pair[1].1.left() + 0.5, "divider before group");
                    let label_bottom = l
                        .group_labels
                        .iter()
                        .map(|(_, r)| r.bottom())
                        .fold(f32::MIN, f32::max);
                    assert!(d.bottom() >= label_bottom, "divider spans the captions");
                }
            }
        }
    }

    #[test]
    fn ribbon_groups_fill_the_top_bar_at_normal_width() {
        for theme in [Theme::Light, Theme::Dark] {
            for tab in RibbonTab::ALL {
                let mut app = LineageApp::new(None);
                app.set_theme(theme);
                app.ribbon.tab = tab;
                let ctx = egui::Context::default();
                for _ in 0..2 {
                    sized_frame(&mut app, &ctx, 1200.0);
                }
                let l = &app.ribbon_layout;
                let view = l.body_scroll.expect("body drawn").viewport;
                assert!(view.width() > 1150.0, "viewport spans the window");
                let first = l.groups.first().unwrap().1;
                let last = l.groups.last().unwrap().1;
                assert!(
                    (first.left() - view.left()).abs() <= 1.0,
                    "{tab:?}: groups start at the left edge"
                );
                assert!(
                    (view.right() - last.right()).abs() <= 1.5,
                    "{tab:?}: groups reach the right edge ({} vs {})",
                    last.right(),
                    view.right()
                );
                // Groups are butted against their dividers: no empty bar.
                let covered: f32 = l.groups.iter().map(|(_, r)| r.width()).sum::<f32>()
                    + l.dividers.iter().map(|r| r.width()).sum::<f32>();
                assert!(
                    covered >= view.width() - 1.5,
                    "{tab:?}: groups cover {covered} of {}",
                    view.width()
                );
                let scroll = l.body_scroll.unwrap();
                assert!(
                    scroll.content_width <= view.width(),
                    "{tab:?}: no scrolling"
                );
                for (label, r) in &l.items {
                    assert!(view.contains_rect(*r), "{tab:?}: {label} visible");
                }
                // Each group's controls sit centred in their wider group.
                for (name, g) in &l.groups {
                    let items: Vec<Rect> = l
                        .items
                        .iter()
                        .map(|(_, r)| *r)
                        .filter(|r| g.x_range().contains(r.center().x))
                        .collect();
                    let left = items.iter().map(|r| r.left()).fold(f32::MAX, f32::min);
                    let right = items.iter().map(|r| r.right()).fold(f32::MIN, f32::max);
                    assert!(
                        ((left + right) / 2.0 - g.center().x).abs() <= 1.0,
                        "{tab:?}/{name}: controls centred"
                    );
                }
            }
        }
    }

    #[test]
    fn ribbon_uses_office_style_button_sizes() {
        let sizes: Vec<(String, ItemSize)> = HOME_GROUPS
            .iter()
            .flat_map(|g| g.items.iter())
            .map(|&i| (ribbon_item_label(i, Theme::Light, 1.0), item_size(i)))
            .collect();
        let size_of = |l: &str| sizes.iter().find(|(s, _)| s == l).unwrap().1;
        for l in ["New", "Open…", "+ Person", "Fit All"] {
            assert_eq!(size_of(l), ItemSize::Large, "{l}");
        }
        for l in ["Save", "Save As…", "Undo", "Redo"] {
            assert_eq!(size_of(l), ItemSize::Small, "{l}");
        }
        for l in ["−", "100%", "+"] {
            assert_eq!(size_of(l), ItemSize::Compact, "{l}");
        }
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let r = |l: &str| item_rect(&app, l).unwrap();
        // Tall buttons are taller than stacked ones; pairs stack.
        assert!(r("New").height() > 2.0 * r("Save").height());
        assert!(
            r("Save").bottom() <= r("Save As…").top(),
            "Save above Save As"
        );
        assert!((r("Save").left() - r("Save As…").left()).abs() < 0.5);
        assert!(r("Undo").bottom() <= r("Redo").top(), "Undo above Redo");
        // Zoom controls form one row.
        assert!((r("−").center().y - r("+").center().y).abs() < 0.5);
        assert!(r("−").right() <= r("100%").left() + 0.5);
        assert!(r("100%").right() <= r("+").left() + 0.5);
    }

    #[test]
    fn keyboard_focused_ribbon_button_shows_a_focus_ring() {
        for theme in [Theme::Light, Theme::Dark] {
            let mut app = LineageApp::new(None);
            app.set_theme(theme);
            let ctx = egui::Context::default();
            run_frame(&mut app, &ctx, vec![]);
            // Tab through the window until a ribbon button has focus.
            let mut shapes = Vec::new();
            for _ in 0..60 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
                    events: vec![
                        egui::Event::PointerGone,
                        egui::Event::Key {
                            key: Key::Tab,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
                out.textures_delta.clear();
                if app.ribbon_layout.focused.is_some() {
                    // Repaint once more: focus moves after this frame drew.
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
                    out.textures_delta.clear();
                    shapes = out.shapes;
                    break;
                }
            }
            let (label, rect) = app
                .ribbon_layout
                .focused
                .clone()
                .expect("Tab reaches a ribbon button");
            assert!(
                ctx.input(|i| i.pointer.hover_pos()).is_none(),
                "{label}: focused without hovering"
            );
            let ring = ribbon_focus_stroke(theme.palette());
            let painted = shapes.iter().any(|c| match &c.shape {
                egui::Shape::Rect(r) => {
                    r.stroke == ring
                        && r.rect.expand(0.5).contains_rect(rect)
                        && rect.expand(0.5).contains_rect(r.rect)
                }
                _ => false,
            });
            assert!(painted, "{}: focus ring around {label}", theme.label());
            assert!(
                crate::theme::contrast(ring.color, theme.palette().ribbon_body) >= 3.0,
                "{}: focus ring visible on the ribbon",
                theme.label()
            );

            // Unfocused buttons get no ring.
            ctx.memory_mut(|m| m.stop_text_input());
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.frame_ui(ui));
            out.textures_delta.clear();
            assert!(app.ribbon_layout.focused.is_none());
            let rings = out
                .shapes
                .iter()
                .filter(|c| matches!(&c.shape, egui::Shape::Rect(r) if r.stroke == ring))
                .count();
            assert_eq!(rings, 0, "{}: no ring without focus", theme.label());
        }
    }

    #[test]
    fn every_ribbon_button_has_its_own_icon() {
        for theme in [Theme::Light, Theme::Dark] {
            let mut seen = Vec::new();
            for tab in RibbonTab::ALL {
                for g in tab.groups() {
                    for &item in g.items {
                        let icon = ribbon_item_icon(item, theme);
                        assert!(!seen.contains(&icon), "{item:?} shares {icon:?}");
                        seen.push(icon);
                    }
                }
            }
        }
        let toggle = RibbonItem::Action(MenuAction::ToggleTheme);
        assert_eq!(
            ribbon_item_icon(toggle, Theme::Light),
            RibbonIcon::DarkTheme
        );
        assert_eq!(
            ribbon_item_icon(toggle, Theme::Dark),
            RibbonIcon::LightTheme
        );
    }

    #[test]
    fn ribbon_icons_and_labels_are_readable_in_light_and_dark() {
        use crate::theme::contrast;
        for theme in [Theme::Light, Theme::Dark] {
            let p = theme.palette();
            let name = theme.label();
            let mut app = LineageApp::new(None);
            app.set_theme(theme);
            let ctx = egui::Context::default();
            run_frame(&mut app, &ctx, vec![]);
            run_frame(&mut app, &ctx, vec![]);
            let w = ctx.global_style().visuals.widgets.clone();
            let icons = ribbon_icon_colors(p);
            for (bg, where_) in [
                (p.ribbon_body, "body"),
                (w.hovered.weak_bg_fill, "hovered button"),
            ] {
                assert!(contrast(p.text, bg) >= 4.5, "{name}: label on {where_}");
                // Non-text graphics need 3:1 (WCAG 1.4.11).
                for (c, what) in [
                    (icons.ink, "icon outline"),
                    (icons.accent, "icon accent"),
                    (icons.accent2, "icon highlight"),
                ] {
                    assert!(contrast(c, bg) >= 3.0, "{name}: {what} on {where_}");
                }
            }
            assert!(
                contrast(p.ribbon_label, p.ribbon_body) >= 4.5,
                "{name}: group captions"
            );
        }
    }

    // ----- branch focus, collapse and minimap -------------------------------

    /// ```text
    /// gpa ─ gma
    ///    │
    /// dad ─ mom
    ///    │
    /// me ─ spouse    sib
    ///    │
    ///   kid
    /// ```
    struct FamilyIds {
        gpa: PersonId,
        gma: PersonId,
        dad: PersonId,
        mom: PersonId,
        me: PersonId,
        spouse: PersonId,
        sib: PersonId,
        kid: PersonId,
    }

    fn family_app() -> (LineageApp, FamilyIds) {
        let mut d = TreeDocument::new();
        let mut add = |n: &str| d.add_person(PersonData::named(n)).unwrap();
        let ids = FamilyIds {
            gpa: add("Grandpa"),
            gma: add("Grandma"),
            dad: add("Dad"),
            mom: add("Mom"),
            me: add("Me"),
            spouse: add("Spouse"),
            sib: add("Sib"),
            kid: add("Kid"),
        };
        d.link_partners(ids.gpa, ids.gma).unwrap();
        d.link_parent(ids.gpa, ids.dad).unwrap();
        d.link_parent(ids.gma, ids.dad).unwrap();
        d.link_partners(ids.dad, ids.mom).unwrap();
        for c in [ids.me, ids.sib] {
            d.link_parent(ids.dad, c).unwrap();
            d.link_parent(ids.mom, c).unwrap();
        }
        d.link_partners(ids.me, ids.spouse).unwrap();
        d.link_parent(ids.me, ids.kid).unwrap();
        d.link_parent(ids.spouse, ids.kid).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        (app, ids)
    }

    fn shown(app: &LineageApp) -> BTreeSet<PersonId> {
        app.layout.nodes.keys().copied().collect()
    }

    fn ids(list: &[PersonId]) -> BTreeSet<PersonId> {
        list.iter().copied().collect()
    }

    fn click_item(app: &mut LineageApp, ctx: &egui::Context, label: &str) {
        let at = item_rect(app, label)
            .unwrap_or_else(|| panic!("{label} drawn"))
            .center();
        click_at(app, ctx, at);
    }

    fn badge_of(app: &LineageApp, id: PersonId) -> Option<Rect> {
        app.canvas_layout
            .badges
            .iter()
            .find(|(b, _)| *b == id)
            .map(|(_, r)| *r)
    }

    #[test]
    fn focus_buttons_filter_the_canvas_without_touching_the_tree() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        let before = app.doc.clone();
        let everyone: BTreeSet<PersonId> = app.doc.person_ids().collect();
        assert_eq!(shown(&app), everyone);

        // Without a selection only "Whole Tree" works.
        click_item(&mut app, &ctx, "Ancestors");
        assert_eq!(app.focus, BranchFocus::All, "disabled without a selection");

        app.selected = Some(f.me);
        run_frame(&mut app, &ctx, vec![]);
        click_item(&mut app, &ctx, "Ancestors");
        assert_eq!(app.focus, BranchFocus::Ancestors(f.me));
        assert_eq!(shown(&app), ids(&[f.me, f.dad, f.mom, f.gpa, f.gma]));
        assert_eq!(app.status, "Showing ancestors of Me");

        click_item(&mut app, &ctx, "Descendants");
        assert_eq!(shown(&app), ids(&[f.me, f.spouse, f.kid]));

        click_item(&mut app, &ctx, "Lineage");
        assert_eq!(
            shown(&app),
            ids(&[f.gpa, f.gma, f.dad, f.mom, f.me, f.spouse, f.kid])
        );
        assert!(!shown(&app).contains(&f.sib));

        click_item(&mut app, &ctx, "Whole Tree");
        assert_eq!(app.focus, BranchFocus::All);
        assert_eq!(shown(&app), everyone);

        assert_eq!(app.doc, before, "focus never edits the tree");
        assert!(!app.history.can_undo(), "and records no undo step");
        assert!(!app.is_modified());
    }

    #[test]
    fn focus_banner_names_the_view_and_shows_all_again() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.canvas_layout.show_all.is_none(), "no banner unfiltered");
        app.set_focus(BranchFocus::Descendants(f.me));
        app.collapsed.insert(f.dad);
        run_frame(&mut app, &ctx, vec![]);
        let button = app.canvas_layout.show_all.expect("banner while focused");
        click_at(&mut app, &ctx, button.center());
        assert_eq!(app.focus, BranchFocus::All);
        assert!(app.collapsed.is_empty());
        assert_eq!(shown(&app).len(), app.doc.len());
        assert!(app.canvas_layout.show_all.is_none());
    }

    #[test]
    fn card_badge_collapses_and_expands_descendants() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        app.show_minimap = false;
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            badge_of(&app, f.dad).is_none(),
            "badge only on hover / selection"
        );
        app.selected = Some(f.dad);
        run_frame(&mut app, &ctx, vec![]);
        assert!(badge_of(&app, f.sib).is_none(), "no badge without children");
        let before = app.doc.clone();

        let badge = badge_of(&app, f.dad).expect("selected parent shows a badge");
        let card = app.camera.rect_to_screen(
            app.canvas_layout.canvas.unwrap(),
            app.layout.rect(f.dad).unwrap(),
        );
        assert!(
            (badge.center() - card.center_bottom()).length() < 0.5,
            "on the card edge"
        );
        click_at(&mut app, &ctx, badge.center());
        assert!(app.collapsed.contains(&f.dad));
        assert_eq!(
            app.selected,
            Some(f.dad),
            "a badge click is not a selection"
        );
        assert_eq!(shown(&app), ids(&[f.gpa, f.gma, f.dad, f.mom]));
        assert_eq!(app.view.hidden_descendants_of(f.dad), 3, "me, sib, kid");
        assert_eq!(app.badge_label(f.dad), "+3");
        assert!(app
            .status
            .starts_with("Collapsed Dad (3 descendants hidden)"));

        // The "+3" badge stays without selection, and expands again.
        app.selected = None;
        run_frame(&mut app, &ctx, vec![]);
        let badge = badge_of(&app, f.dad).expect("collapsed badge always shows");
        click_at(&mut app, &ctx, badge.center());
        assert!(app.collapsed.is_empty());
        assert_eq!(shown(&app).len(), app.doc.len());

        assert_eq!(app.doc, before, "collapse never edits the tree");
        assert!(!app.history.can_undo());
        assert!(!app.is_modified());
    }

    #[test]
    fn expand_all_and_inspector_toggle_share_the_collapsed_set() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        // Expand All is disabled with nothing collapsed.
        click_item(&mut app, &ctx, "Expand All");
        assert!(app.status != "Expanded every branch");

        app.toggle_collapsed(f.me);
        app.toggle_collapsed(f.gpa);
        app.toggle_collapsed(f.sib); // no children: ignored
        assert_eq!(app.collapsed, ids(&[f.me, f.gpa]));
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app), ids(&[f.gpa, f.gma]));
        click_item(&mut app, &ctx, "Expand All");
        assert!(app.collapsed.is_empty());
        assert_eq!(app.status, "Expanded every branch");
        assert_eq!(shown(&app).len(), app.doc.len());
        assert!(!app.history.can_undo());
    }

    #[test]
    fn deleting_the_focused_person_falls_back_to_the_whole_tree() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        app.set_focus(BranchFocus::Descendants(f.me));
        app.collapsed.insert(f.kid);
        app.collapsed.insert(f.me);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app), ids(&[f.me, f.spouse]));

        app.delete(f.me);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.focus, BranchFocus::All, "anchor gone");
        assert!(!app.collapsed.contains(&f.me), "deleted ids pruned");
        assert_eq!(
            app.status,
            "The focused person is gone; showing the whole tree"
        );
        assert_eq!(shown(&app).len(), app.doc.len());

        // Undo brings the person back; the view stays usable.
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.doc.contains(f.me));
        assert_eq!(app.focus, BranchFocus::All);
        assert!(shown(&app).contains(&f.me));
    }

    #[test]
    fn new_open_and_import_reset_focus_and_collapse() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        let reset = |app: &mut LineageApp| {
            app.set_focus(BranchFocus::Lineage(f.me));
            app.collapsed.insert(f.dad);
            app.show_minimap = true;
        };
        reset(&mut app);
        app.new_document();
        assert_eq!(app.focus, BranchFocus::All);
        assert!(app.collapsed.is_empty());

        let (mut app, f) = family_app();
        let path = temp_path("focus-open");
        app.save_to(&path);
        reset(&mut app);
        app.open_path(&path);
        assert_eq!(app.focus, BranchFocus::All);
        assert!(app.collapsed.is_empty());
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app).len(), app.doc.len());
        let _ = std::fs::remove_file(&path);

        reset(&mut app);
        let ged = write_ged(
            "focus-reset",
            "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n0 @I1@ INDI\n1 NAME Ann /Lee/\n0 TRLR\n",
        );
        app.import_path(&ged);
        assert_eq!(app.doc.len(), 1);
        assert_eq!(app.focus, BranchFocus::All);
        assert!(app.collapsed.is_empty());
        let _ = std::fs::remove_file(&ged);
        let _ = f;
    }

    #[test]
    fn search_and_new_people_reveal_hidden_branches() {
        let (mut app, f) = family_app();
        let ctx = egui::Context::default();
        app.toggle_collapsed(f.dad);
        app.toggle_collapsed(f.spouse);
        run_frame(&mut app, &ctx, vec![]);
        assert!(!shown(&app).contains(&f.kid));
        app.search = "kid".into();
        app.refresh_search();
        app.goto_result(0);
        assert_eq!(app.selected, Some(f.kid));
        assert!(app.view.is_visible(f.kid), "search result revealed");
        assert!(
            app.collapsed.is_empty(),
            "both collapsed ancestors expanded"
        );

        app.set_focus(BranchFocus::Ancestors(f.me));
        app.jump_to(f.sib);
        assert_eq!(app.focus, BranchFocus::All, "out-of-focus target");
        assert!(app.view.is_visible(f.sib));

        // A child added under a collapsed person shows up selected.
        app.toggle_collapsed(f.me);
        let r = app.mutate(|d| d.add_child(f.me, PersonData::named("New kid")));
        app.apply_add(r);
        let new = app.selected.unwrap();
        assert!(app.view.is_visible(new));
        assert!(!app.collapsed.contains(&f.me));
    }

    #[test]
    fn canvas_culls_offscreen_cards_and_connectors() {
        let ctx = egui::Context::default();
        let mut app = LineageApp::new(None);
        app.replace_document(lineage_core::synthetic::generate(2_000, 11), None);
        // Fit All (requested by replace_document): the whole tree is in
        // view, so nothing is culled.
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let cl = &app.canvas_layout;
        assert_eq!(cl.painted_cards.len(), 2_000, "fit all paints everyone");
        assert_eq!(cl.painted_junctions, app.layout.junctions.len());
        assert_eq!(cl.painted_partner_links, app.doc.partner_links().count());

        // Zoom in on one person: only cards near them are painted.
        let target = app.doc.person_ids().nth(1_000).unwrap();
        let r = app.layout.rect(target).unwrap();
        let (cx, cy) = r.center();
        app.camera = Camera {
            center: pos2(cx, cy),
            zoom: 1.0,
        };
        run_frame(&mut app, &ctx, vec![]);
        let canvas = app.canvas_layout.canvas.unwrap();
        let painted: BTreeSet<PersonId> = app.canvas_layout.painted_cards.iter().copied().collect();
        assert!(painted.contains(&target), "the on-screen card renders");
        assert!(
            !painted.is_empty() && painted.len() < 200,
            "{} of 2000 cards painted",
            painted.len()
        );
        let margin = CULL_MARGIN_PX + 1.0;
        for id in app.doc.person_ids() {
            let screen = app
                .camera
                .rect_to_screen(canvas, app.layout.rect(id).unwrap());
            let on_screen = screen.intersects(canvas);
            if on_screen {
                assert!(painted.contains(&id), "visible card {id} must be painted");
            } else if !screen.intersects(canvas.expand(margin)) {
                assert!(!painted.contains(&id), "off-screen card {id} was painted");
            }
        }
        let cl = &app.canvas_layout;
        assert!(cl.painted_junctions > 0 && cl.painted_junctions < app.layout.junctions.len() / 4);
        assert!(cl.painted_partner_links < app.doc.partner_links().count() / 4);
        // Every junction or partner connector that crosses the canvas is
        // still drawn: none of a visible card's links are dropped.
        for (a, b) in app.doc.partner_links() {
            let ra = app
                .camera
                .rect_to_screen(canvas, app.layout.rect(a).unwrap());
            let rb = app
                .camera
                .rect_to_screen(canvas, app.layout.rect(b).unwrap());
            if ra.intersects(canvas) && rb.intersects(canvas) {
                assert!(painted.contains(&a) && painted.contains(&b));
            }
        }

        // Panning far away from the tree paints nothing.
        app.camera.center = pos2(-1.0e6, -1.0e6);
        run_frame(&mut app, &ctx, vec![]);
        let cl = &app.canvas_layout;
        assert!(cl.painted_cards.is_empty());
        assert_eq!((cl.painted_junctions, cl.painted_partner_links), (0, 0));
    }

    #[test]
    fn minimap_toggles_and_hides_on_empty_trees() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.show_minimap, "on by default");
        assert!(
            app.canvas_layout.minimap.is_none(),
            "hidden on an empty tree"
        );

        let (mut app, _) = family_app();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let map = app.canvas_layout.minimap.expect("minimap with a tree");
        let canvas = app.canvas_layout.canvas.unwrap();
        assert!(canvas.contains_rect(map));
        assert!(
            (canvas.right() - map.right() - MINIMAP_MARGIN).abs() < 0.5
                && (canvas.bottom() - map.bottom() - MINIMAP_MARGIN).abs() < 0.5,
            "bottom-right corner"
        );
        let view = app.canvas_layout.minimap_view.unwrap();
        assert!(map.contains_rect(view), "viewport box inside the map");

        dispatch_frame(&mut app, &ctx, MenuAction::ToggleMinimap);
        assert!(!app.show_minimap);
        assert!(app.canvas_layout.minimap.is_none());
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        click_item(&mut app, &ctx, "Minimap");
        assert!(app.show_minimap, "ribbon button toggles it back");
        assert!(app.canvas_layout.minimap.is_some());

        // Zooming in shrinks the viewport box.
        let before = app.canvas_layout.minimap_view.unwrap();
        app.request_zoom(3.0);
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let after = app.canvas_layout.minimap_view.unwrap();
        assert!(
            after.width() < before.width() * 0.6,
            "{before:?} → {after:?}"
        );
    }

    #[test]
    fn minimap_click_glides_the_camera_there() {
        let (mut app, _) = family_app();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        app.request_zoom(4.0);
        run_frame(&mut app, &ctx, vec![]);
        let map = app.canvas_layout.minimap.unwrap();
        let target_at = map.left_top() + vec2(30.0, 40.0);
        let want = MinimapTransform::new(map, app.layout.bounds).to_world(target_at);
        let start = app.camera.center;
        let zoom = app.camera.zoom;

        click_at(&mut app, &ctx, target_at);
        assert_eq!(app.selected, None, "the canvas under it is not clicked");
        assert_eq!(app.camera.zoom, zoom, "panning keeps the zoom");
        let moved = app.camera.center;
        assert!(
            app.pan_target.is_some() && moved != want,
            "glides rather than jumping"
        );
        assert!(
            (moved - want).length() < (start - want).length(),
            "on its way"
        );
        for _ in 0..120 {
            run_frame(&mut app, &ctx, vec![]);
        }
        assert!(app.pan_target.is_none(), "glide finishes");
        assert!(
            (app.camera.center - want).length() < 1e-3,
            "{:?}",
            app.camera.center
        );
    }

    #[test]
    fn minimap_drag_pans_the_camera_along() {
        let (mut app, _) = family_app();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let map = app.canvas_layout.minimap.unwrap();
        let xf = MinimapTransform::new(map, app.layout.bounds);
        let from = map.center() - vec2(40.0, 10.0);
        let to = map.center() + vec2(40.0, 10.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(from)]);
        run_frame(&mut app, &ctx, vec![button(from, true)]);
        let mut seen = Vec::new();
        for i in 1..=8 {
            let at = from + (to - from) * (i as f32 / 8.0);
            run_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(at)]);
            seen.push(app.camera.center);
            if i > 2 {
                assert!(
                    (app.camera.center - xf.to_world(at)).length() < 1e-3,
                    "follows the pointer at step {i}"
                );
            }
        }
        run_frame(&mut app, &ctx, vec![button(to, false)]);
        run_frame(&mut app, &ctx, vec![egui::Event::PointerGone]);
        assert!((app.camera.center - xf.to_world(to)).length() < 1e-3);
        assert!(seen.windows(2).all(|w| w[1].x >= w[0].x), "moves steadily");
        assert!(app.pan_target.is_none());
    }

    #[test]
    fn minimap_geometry_round_trips_and_needs_room() {
        let map = Rect::from_min_size(pos2(500.0, 400.0), MINIMAP_SIZE);
        let bounds = lineage_core::Rect::new(-100.0, 50.0, 4000.0, 600.0);
        let xf = MinimapTransform::new(map, bounds);
        let inner = map.shrink(MINIMAP_PAD).expand(0.01);
        let whole = xf.rect_to_map(bounds);
        assert!(inner.contains_rect(whole), "{whole:?} fits");
        assert!((whole.center() - inner.center()).length() < 0.01, "centred");
        let w = pos2(1234.0, 321.0);
        assert!((xf.to_world(xf.to_map(w)) - w).length() < 1e-2);
        assert!(minimap_rect(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 600.0))).is_none());
        assert!(minimap_rect(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))).is_some());
    }

    #[test]
    fn explore_commands_are_reachable_at_the_minimum_width() {
        let (mut app, f) = family_app();
        app.set_module_enabled(dynasty::ID, true);
        let ctx = egui::Context::default();
        app.selected = Some(f.me);
        app.ribbon.tab = RibbonTab::Explore;
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            group_labels(&app),
            ["Analyze", "Focus", "Dynasty", "Overview"]
        );
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        let labels: Vec<String> = EXPLORE_GROUPS
            .iter()
            .flat_map(|g| g.items.iter())
            .map(|&i| ribbon_item_label(i, app.theme, app.camera.zoom))
            .collect();
        for label in labels.iter().rev().chain(labels.iter()) {
            let r = scroll_ribbon_to(&mut app, &ctx, label);
            assert!(window.contains_rect(r), "{label} reachable at 640px");
        }
        // Groups keep their order and labels sit below their buttons.
        let groups = app.ribbon_layout.groups.clone();
        for pair in groups.windows(2) {
            assert!(pair[0].1.right() <= pair[1].1.left() + 0.5);
        }
        let r = scroll_ribbon_to(&mut app, &ctx, "Lineage");
        narrow_click(&mut app, &ctx, r.center());
        assert_eq!(
            app.focus,
            BranchFocus::Lineage(f.me),
            "works once scrolled to"
        );
        let r = scroll_ribbon_to(&mut app, &ctx, "Minimap");
        let on = app.show_minimap;
        narrow_click(&mut app, &ctx, r.center());
        assert_eq!(app.show_minimap, !on);
    }

    #[test]
    fn explore_uses_office_style_sizes_for_focus_controls() {
        assert_eq!(
            item_size(RibbonItem::Focus(FocusMode::All)),
            ItemSize::Large
        );
        for item in [
            RibbonItem::Focus(FocusMode::Ancestors),
            RibbonItem::Focus(FocusMode::Descendants),
            RibbonItem::Focus(FocusMode::Lineage),
            RibbonItem::ExpandAll,
        ] {
            assert_eq!(item_size(item), ItemSize::Small, "{item:?}");
        }
        assert_eq!(
            item_size(RibbonItem::Action(MenuAction::ToggleMinimap)),
            ItemSize::Large
        );
        assert_eq!(
            FocusMode::of(BranchFocus::Lineage(PersonId(1))),
            FocusMode::Lineage
        );
        for mode in [
            FocusMode::All,
            FocusMode::Ancestors,
            FocusMode::Descendants,
            FocusMode::Lineage,
        ] {
            assert_eq!(FocusMode::of(mode.around(PersonId(4))), mode);
            assert!(!mode.hint().is_empty());
        }
    }

    #[test]
    fn focus_badges_and_minimap_are_readable_in_light_and_dark() {
        use crate::theme::contrast;
        for theme in [Theme::Light, Theme::Dark] {
            let p = theme.palette();
            let name = theme.label();
            // An "on" ribbon toggle: label and icons on its fill.
            let icons = ribbon_icon_colors(p);
            assert!(
                contrast(p.text, p.card_selected) >= 4.5,
                "{name}: active label"
            );
            for (c, what) in [
                (icons.ink, "ink"),
                (icons.accent, "accent"),
                (icons.accent2, "highlight"),
            ] {
                assert!(contrast(c, p.card_selected) >= 3.0, "{name}: active {what}");
            }
            assert!(
                contrast(p.selection_stroke, p.ribbon_body) >= 3.0,
                "{name}: active outline"
            );
            // Badges, collapsed and expanded, hovered or not.
            for collapsed in [false, true] {
                for hovered in [false, true] {
                    let (fill, text, stroke) = badge_colors(p, collapsed, hovered);
                    assert!(
                        contrast(text, fill) >= 4.5,
                        "{name}: badge text (collapsed {collapsed}, hovered {hovered})"
                    );
                    let edge = if stroke.is_empty() {
                        fill
                    } else {
                        stroke.color
                    };
                    assert!(
                        contrast(edge, p.card_fill) >= 3.0 || contrast(edge, p.canvas_bg) >= 3.0,
                        "{name}: badge stands out"
                    );
                }
            }
            // Minimap cards, selection, path and viewport on its background.
            for (c, what) in [
                (p.connector, "cards"),
                (p.selection_stroke, "selection"),
                (p.path_highlight, "path"),
                (p.ribbon_accent, "viewport"),
            ] {
                assert!(contrast(c, p.ribbon_body) >= 3.0, "{name}: minimap {what}");
            }
            assert!(
                contrast(p.text, p.ribbon_body) >= 4.5,
                "{name}: banner text"
            );
        }
    }

    // ----- houses, titles and succession ----------------------------------

    /// King → Prince → Grandson (ruler) of house Wessex; the prince's
    /// wife married in from Mercia; a Mercian ruler with no heirs; a
    /// commoner with no house.
    struct Dynasty {
        king: PersonId,
        prince: PersonId,
        wife: PersonId,
        grandson: PersonId,
        offa: PersonId,
        commoner: PersonId,
    }

    fn royal(name: &str, house: &str, ruler: bool) -> PersonData {
        PersonData {
            name: name.into(),
            house: house.into(),
            is_ruler: ruler,
            ..PersonData::default()
        }
    }

    fn dynasty_app() -> (LineageApp, Dynasty) {
        let (d, people) = dynasty_doc();
        let mut app = LineageApp::new(None);
        app.set_module_enabled(dynasty::ID, true);
        app.replace_document(d, None);
        (app, people)
    }

    /// The dynasty tree in an app with the default (Dynasty off) modules.
    fn dynasty_app_default_modules() -> (LineageApp, Dynasty) {
        let (d, people) = dynasty_doc();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        (app, people)
    }

    fn dynasty_doc() -> (TreeDocument, Dynasty) {
        let mut d = TreeDocument::new();
        let king = d.add_person(royal("Alfred", "Wessex", true)).unwrap();
        let prince = d.add_child(king, royal("Edward", "Wessex", false)).unwrap();
        let wife = d
            .add_partner(prince, royal("Ælfflæd", "Mercia", false))
            .unwrap();
        let grandson = d
            .add_child_with(prince, Some(wife), royal("Æthelstan", "Wessex", true))
            .unwrap();
        let offa = d.add_person(royal("Offa", "Mercia", true)).unwrap();
        let commoner = d.add_person(PersonData::named("Commoner")).unwrap();
        d.person_data_mut(king).unwrap().title = "King of Wessex".into();
        (
            d,
            Dynasty {
                king,
                prince,
                wife,
                grandson,
                offa,
                commoner,
            },
        )
    }

    fn data_of(app: &LineageApp, id: PersonId) -> PersonData {
        app.doc.person(id).unwrap().data.clone()
    }

    #[test]
    fn house_and_title_fields_coalesce_and_undo_redo() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        type_into(&mut app, a, TextField::House, "Wessex");
        assert_eq!(app.history.undo_len(), start + 1, "one step per session");
        type_into(&mut app, a, TextField::Title, "the Great");
        assert_eq!(app.history.undo_len(), start + 2, "new field, new step");
        app.end_text_edit();
        let p = data_of(&app, a);
        assert_eq!(
            (p.house.as_str(), p.title.as_str()),
            ("Wessex", "the Great")
        );
        assert_eq!(
            app.doc.search_people("wessex"),
            vec![a],
            "search matches house"
        );
        app.undo();
        assert_eq!(data_of(&app, a).title, "");
        assert_eq!(data_of(&app, a).house, "Wessex");
        app.undo();
        assert_eq!(data_of(&app, a).house, "");
        app.redo();
        app.redo();
        assert_eq!(data_of(&app, a).title, "the Great");
    }

    #[test]
    fn sex_dropdown_is_its_own_undo_step() {
        use lineage_core::Sex;
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let start = app.history.undo_len();
        let rev = app.revision;
        assert_eq!(data_of(&app, a).sex, Sex::Unspecified);
        let (combo, options) = app.sex_combo.clone().expect("inspector shows the dropdown");
        assert!(options.is_empty(), "closed until clicked");
        click_at(&mut app, &ctx, combo.center());
        let (_, options) = app.sex_combo.clone().unwrap();
        assert_eq!(
            options.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            Sex::ALL,
            "every option is offered, in order"
        );
        let other = options.iter().find(|(s, _)| *s == Sex::Other).unwrap().1;
        click_at(&mut app, &ctx, other.center());
        assert_eq!(data_of(&app, a).sex, Sex::Other, "picking sets the sex");
        assert_eq!(app.history.undo_len(), start + 1, "one step");
        assert!(app.revision > rev);
        assert!(app.is_modified());
        app.undo();
        assert_eq!(data_of(&app, a).sex, Sex::Unspecified);
        app.redo();
        assert_eq!(data_of(&app, a).sex, Sex::Other);
        // Setting the same value again records nothing.
        app.set_sex(a, Sex::Other);
        assert_eq!(app.history.undo_len(), start + 1);
        app.set_sex(a, Sex::Female);
        assert_eq!(app.history.undo_len(), start + 2);
        app.undo();
        assert_eq!(data_of(&app, a).sex, Sex::Other);
        // Back to Unspecified leaves no trace in the saved file.
        app.set_sex(a, Sex::Unspecified);
        assert!(!lineage_core::file::to_json(&app.doc).contains("sex"));
    }

    #[test]
    fn ruler_checkbox_is_its_own_undo_step() {
        let (mut app, a) = app_with_person();
        app.set_module_enabled(dynasty::ID, true);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let start = app.history.undo_len();
        let rect = app.ruler_checkbox.expect("inspector shows the ruler box");
        click_at(&mut app, &ctx, rect.center());
        assert!(data_of(&app, a).is_ruler, "clicking ticks the box");
        assert_eq!(app.history.undo_len(), start + 1);
        app.undo();
        assert!(!data_of(&app, a).is_ruler);
        app.redo();
        assert!(data_of(&app, a).is_ruler);
        // Setting the same value again records nothing.
        app.set_ruler(a, true);
        assert_eq!(app.history.undo_len(), start + 1);
        // Typing then ticking: two separate steps, typing undone last.
        type_into(&mut app, a, TextField::Title, "Duke");
        app.set_ruler(a, false);
        assert_eq!(app.history.undo_len(), start + 3);
        app.undo();
        assert!(data_of(&app, a).is_ruler);
        assert_eq!(data_of(&app, a).title, "Duke");
    }

    #[test]
    fn house_field_completes_houses_of_the_tree() {
        let (mut app, d) = dynasty_app();
        app.selected = Some(d.commoner);
        let ctx = egui::Context::default();
        typed_place(&mut app, &ctx, TextField::House, "mer");
        assert!(popup_rect(&ctx, TextField::House).is_some(), "popup open");
        let start = app.history.undo_len();
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_eq!(data_of(&app, d.commoner).house, "Mercia");
        assert_eq!(
            app.history.undo_len(),
            start,
            "accept joins the typing step"
        );
        app.end_text_edit();
        app.undo();
        assert_eq!(data_of(&app, d.commoner).house, "");
    }

    #[test]
    fn house_suggestions_rank_prefix_first_and_skip_exact() {
        let houses: Vec<String> = ["Mercia", "Normandy", "Wessex", "York of Mercia"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            suggest_houses("mer", &houses, 8),
            ["Mercia", "York of Mercia"]
        );
        assert_eq!(suggest_houses("MERCIA", &houses, 8), ["York of Mercia"]);
        assert_eq!(suggest_houses("", &houses, 2), ["Mercia", "Normandy"]);
        assert!(suggest_houses("zzz", &houses, 8).is_empty());
    }

    #[test]
    fn cards_draw_house_bars_crowns_and_subtitles() {
        let (mut app, d) = dynasty_app();
        // This test expects the full subtitle in the compact card layout.
        app.set_show_portraits(false);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let cl = &app.canvas_layout;
        let barred: BTreeSet<PersonId> = cl.house_bars.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(
            barred,
            ids(&[d.king, d.prince, d.wife, d.grandson, d.offa]),
            "every housed card, nobody else"
        );
        let pal = app.palette();
        let color = |id: PersonId| cl.house_bars.iter().find(|b| b.0 == id).unwrap().2;
        assert_eq!(color(d.king), color(d.grandson), "same house, same colour");
        assert_eq!(
            color(d.king),
            pal.house_accents[lineage_core::house_color_index("Wessex").unwrap()]
        );
        let crowned: BTreeSet<PersonId> = cl.crowns.iter().map(|(id, _)| *id).collect();
        assert_eq!(crowned, ids(&[d.king, d.grandson, d.offa]));
        let z = app.camera.zoom;
        for (id, bar, _) in &cl.house_bars {
            let card = app
                .camera
                .rect_to_screen(cl.canvas.unwrap(), app.layout.rect(*id).unwrap());
            assert!(card.expand(0.5).contains_rect(*bar), "bar inside card");
            assert!(bar.width() <= card::HOUSE_BAR_WIDTH * z + 0.01);
        }
        for (id, crown) in &cl.crowns {
            let card = app
                .camera
                .rect_to_screen(cl.canvas.unwrap(), app.layout.rect(*id).unwrap());
            assert!(card.contains_rect(*crown), "crown inside card");
            assert!(crown.center().x > card.center().x && crown.center().y < card.center().y);
        }
        let sub = |id: PersonId| {
            cl.subtitles
                .iter()
                .find(|s| s.0 == id)
                .map(|s| (s.1.clone(), s.2))
        };
        assert_eq!(sub(d.king).unwrap().0, "King of Wessex · Wessex");
        assert_eq!(sub(d.prince).unwrap().0, "Wessex");
        assert!(sub(d.commoner).is_none());
        for (id, _, rect) in &cl.subtitles {
            let card = app
                .camera
                .rect_to_screen(cl.canvas.unwrap(), app.layout.rect(*id).unwrap());
            assert!(card.contains_rect(*rect), "subtitle inside card");
        }
    }

    #[test]
    fn succession_toggle_highlights_rulers_and_their_links() {
        let (mut app, d) = dynasty_app();
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            app.canvas_layout.succession_cards.is_empty(),
            "off by default"
        );
        assert_eq!(app.canvas_layout.succession_segments, 0);
        let before = app.doc.clone();
        let undo = app.history.undo_len();
        click_item(&mut app, &ctx, "Succession");
        assert!(app.succession);
        run_frame(&mut app, &ctx, vec![]);
        let cards: BTreeSet<PersonId> =
            app.canvas_layout.succession_cards.iter().copied().collect();
        assert_eq!(cards, ids(&[d.king, d.prince, d.grandson, d.offa]));
        assert!(
            !cards.contains(&d.wife),
            "married-in parent is not on the line"
        );
        // King → prince and prince → grandson are highlighted.
        assert!(app.canvas_layout.succession_segments >= 4);
        assert_eq!(app.doc, before, "a view setting only");
        assert_eq!(app.history.undo_len(), undo);
        // The cache follows edits: un-marking the grandson drops the line.
        app.set_ruler(d.grandson, false);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.canvas_layout.succession_segments, 0);
        assert!(!app.canvas_layout.succession_cards.contains(&d.prince));
        click_item(&mut app, &ctx, "Succession");
        assert!(!app.succession);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.canvas_layout.succession_cards.is_empty());
    }

    #[test]
    fn house_filter_shows_one_house_without_touching_the_document() {
        let (mut app, d) = dynasty_app();
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        let before = app.doc.clone();
        let undo = app.history.undo_len();
        click_item(&mut app, &ctx, "House Filter");
        assert_eq!(
            *app.tree_houses(),
            vec!["Mercia".to_string(), "Wessex".to_string()]
        );
        app.set_house_filter(Some("Mercia".into()));
        run_frame(&mut app, &ctx, vec![]);
        // Mercians plus their partners (the prince married in).
        assert_eq!(shown(&app), ids(&[d.wife, d.prince, d.offa]));
        assert!(
            app.canvas_layout.show_all.is_some(),
            "banner names the filter"
        );
        assert_eq!(app.doc, before);
        assert_eq!(app.history.undo_len(), undo);
        app.set_house_filter(Some("wessex".into()));
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app), ids(&[d.king, d.prince, d.wife, d.grandson]));
        // Revealing someone outside the house drops the filter.
        app.ensure_visible(d.commoner);
        assert_eq!(app.house_filter, None);
        assert!(shown(&app).contains(&d.commoner));
        // A filter whose house disappears is dropped with a note.
        app.set_house_filter(Some("Mercia".into()));
        for id in [d.wife, d.offa] {
            app.mutate(|doc| {
                doc.person_data_mut(id).unwrap().house.clear();
                Ok::<_, ()>(())
            })
            .unwrap();
        }
        app.mark_structure_changed();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.house_filter, None);
        assert!(app.status.contains("Mercia"), "{}", app.status);
        assert_eq!(shown(&app).len(), app.doc.len());
        // Show All clears the filter too.
        app.set_house_filter(Some("Wessex".into()));
        run_frame(&mut app, &ctx, vec![]);
        let button = app.canvas_layout.show_all.expect("banner");
        click_at(&mut app, &ctx, button.center());
        assert_eq!(app.house_filter, None);
    }

    #[test]
    fn house_filter_menu_picks_a_house() {
        let (mut app, d) = dynasty_app();
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        click_item(&mut app, &ctx, "House Filter");
        run_frame(&mut app, &ctx, vec![]);
        let menu = app.ribbon_layout.house_menu.clone();
        let labels: Vec<&str> = menu.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["Mercia", "Wessex"]);
        let found = menu.iter().find(|(l, _)| l == "Wessex").map(|(_, r)| *r);
        let r = found.expect("menu lists Wessex");
        click_at(&mut app, &ctx, r.center());
        assert_eq!(app.house_filter.as_deref(), Some("Wessex"));
        assert!(!shown(&app).contains(&d.offa));
    }

    #[test]
    fn dynasty_controls_are_reachable_at_the_minimum_width() {
        let (mut app, _) = dynasty_app();
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        for label in ["House Filter", "Succession"] {
            let r = scroll_ribbon_to(&mut app, &ctx, label);
            assert!(window.contains_rect(r), "{label} reachable at 640px");
        }
        let r = scroll_ribbon_to(&mut app, &ctx, "Succession");
        narrow_click(&mut app, &ctx, r.center());
        assert!(app.succession, "works once scrolled to");
        assert_eq!(item_size(RibbonItem::Succession), ItemSize::Large);
        assert_eq!(item_size(RibbonItem::HouseFilter), ItemSize::Large);
    }

    #[test]
    fn house_filter_is_disabled_without_houses() {
        let (mut app, _) = family_app();
        app.set_module_enabled(dynasty::ID, true);
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Explore;
        run_frame(&mut app, &ctx, vec![]);
        click_item(&mut app, &ctx, "House Filter");
        assert_eq!(app.house_filter, None);
        assert!(app.tree_houses().is_empty());
    }

    // ----- optional modules ------------------------------------------------

    #[test]
    fn dynasty_module_is_off_by_default_and_hides_all_its_ui() {
        let (mut app, d) = dynasty_app_default_modules();
        assert!(!app.modules.is_enabled(dynasty::ID), "opt-in");
        app.selected = Some(d.king);
        app.ribbon.tab = RibbonTab::Explore;
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(group_labels(&app), ["Analyze", "Focus", "Overview"]);
        assert!(item_rect(&app, "Succession").is_none());
        assert!(item_rect(&app, "House Filter").is_none());
        assert!(app.ruler_checkbox.is_none(), "no Dynasty & Title section");
        let cl = &app.canvas_layout;
        assert!(cl.house_bars.is_empty(), "no house bars");
        assert!(cl.crowns.is_empty(), "no crowns");
        assert!(cl.subtitles.is_empty(), "no title · house lines");
        // Hidden commands can not be reached another way either.
        app.toggle_succession();
        assert!(!app.succession);
        app.set_house_filter(Some("Wessex".into()));
        assert_eq!(app.house_filter, None);
        // The data is still there, only hidden.
        assert!(data_of(&app, d.king).is_ruler);
        assert_eq!(data_of(&app, d.king).title, "King of Wessex");

        // Enabling shows everything at once, without a restart.
        app.set_module_enabled(dynasty::ID, true);
        assert!(
            app.status.contains("Dynasty module enabled"),
            "{}",
            app.status
        );
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(
            group_labels(&app),
            ["Analyze", "Focus", "Dynasty", "Overview"]
        );
        assert!(app.ruler_checkbox.is_some(), "Dynasty & Title section");
        let cl = &app.canvas_layout;
        assert!(!cl.house_bars.is_empty());
        assert!(!cl.crowns.is_empty());
        assert!(!cl.subtitles.is_empty());
        click_item(&mut app, &ctx, "Succession");
        assert!(app.succession);
        run_frame(&mut app, &ctx, vec![]);
        assert!(!app.canvas_layout.succession_cards.is_empty());

        // And disabling hides it all again.
        app.set_module_enabled(dynasty::ID, false);
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(group_labels(&app), ["Analyze", "Focus", "Overview"]);
        let cl = &app.canvas_layout;
        assert!(cl.house_bars.is_empty() && cl.crowns.is_empty() && cl.subtitles.is_empty());
        assert!(cl.succession_cards.is_empty());
        assert_eq!(cl.succession_segments, 0);
        assert!(app.ruler_checkbox.is_none());
    }

    #[test]
    fn disabling_dynasty_clears_an_active_house_filter_and_succession() {
        let (mut app, d) = dynasty_app();
        let ctx = egui::Context::default();
        app.set_house_filter(Some("Mercia".into()));
        app.toggle_succession();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app), ids(&[d.wife, d.prince, d.offa]));
        assert!(!app.canvas_layout.succession_cards.is_empty());
        let (before, undo) = (app.doc.clone(), app.history.undo_len());
        let modified = app.is_modified();

        app.set_module_enabled(dynasty::ID, false);
        assert_eq!(app.house_filter, None, "filter dropped");
        assert!(!app.succession, "highlight dropped");
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app).len(), app.doc.len(), "whole tree shown again");
        assert!(app.canvas_layout.show_all.is_none(), "no stale banner");
        assert!(app.canvas_layout.succession_cards.is_empty());
        assert_eq!(app.doc, before, "the tree is untouched");
        assert_eq!(app.history.undo_len(), undo, "not an undo step");
        assert_eq!(app.is_modified(), modified);

        // Re-enabling does not bring the old view state back by surprise.
        app.set_module_enabled(dynasty::ID, true);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.house_filter, None);
        assert!(!app.succession);
        assert_eq!(shown(&app).len(), app.doc.len());
    }

    #[test]
    fn modules_dialog_opens_from_menu_and_ribbon_and_toggles_dynasty() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::Modules);
        assert!(app.show_modules);
        assert!(app.modal_open(), "a modal dialog");
        run_frame(&mut app, &ctx, vec![]);
        let toggle = |app: &LineageApp| {
            app.modules_layout
                .toggles
                .iter()
                .find(|(id, _)| *id == dynasty::ID)
                .map(|(_, r)| *r)
                .expect("dialog lists Dynasty")
        };
        let r = toggle(&app);
        click_at(&mut app, &ctx, r.center());
        assert!(app.modules.is_enabled(dynasty::ID), "ticking enables");
        assert!(app.show_modules, "dialog stays open");
        let r = toggle(&app);
        click_at(&mut app, &ctx, r.center());
        assert!(!app.modules.is_enabled(dynasty::ID), "unticking disables");
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert!(!app.show_modules, "Escape closes it");

        app.ribbon.tab = RibbonTab::View;
        run_frame(&mut app, &ctx, vec![]);
        click_item(&mut app, &ctx, "Modules…");
        assert!(app.show_modules, "the ribbon opens it too");
    }

    #[test]
    fn module_preference_persists_and_tolerates_unknown_ids() {
        #[derive(Default)]
        struct Mem(std::collections::HashMap<String, String>);
        impl eframe::Storage for Mem {
            fn get_string(&self, key: &str) -> Option<String> {
                self.0.get(key).cloned()
            }
            fn set_string(&mut self, key: &str, value: String) {
                self.0.insert(key.to_owned(), value);
            }
            fn remove_string(&mut self, key: &str) {
                self.0.remove(key);
            }
            fn flush(&mut self) {}
        }
        let mut app = LineageApp::new(None);
        let mut mem = Mem::default();
        eframe::App::save(&mut app, &mut mem);
        assert_eq!(mem.0[MODULES_KEY], "", "nothing enabled by default");
        app.set_module_enabled(dynasty::ID, true);
        eframe::App::save(&mut app, &mut mem);
        assert_eq!(mem.0[MODULES_KEY], "dynasty");

        // A restart reads it back.
        let mut next = LineageApp::new(None);
        next.set_enabled_modules_from_storage(&mem.0[MODULES_KEY]);
        assert!(next.modules.is_enabled(dynasty::ID));

        // Unknown ids (from a newer version) and junk are ignored but kept.
        let mut other = LineageApp::new(None);
        other.set_enabled_modules_from_storage(" future-maps ,, dynasty,Bad Id");
        assert!(other.modules.is_enabled(dynasty::ID));
        assert_eq!(other.unknown_modules, ["Bad Id", "future-maps"]);
        let ctx = egui::Context::default();
        run_frame(&mut other, &ctx, vec![]);
        eframe::App::save(&mut other, &mut mem);
        assert_eq!(mem.0[MODULES_KEY], "Bad Id,dynasty,future-maps");
        other.set_module_enabled(dynasty::ID, false);
        eframe::App::save(&mut other, &mut mem);
        assert_eq!(mem.0[MODULES_KEY], "Bad Id,future-maps");

        let mut junk = LineageApp::new(None);
        junk.set_enabled_modules_from_storage("");
        assert!(junk.modules.is_empty());
        junk.set_enabled_modules_from_storage("only-unknown");
        assert!(junk.modules.is_empty());
        dispatch_frame(&mut junk, &ctx, MenuAction::Modules);
        run_frame(&mut junk, &ctx, vec![]);
    }

    // ----- data packs --------------------------------------------------------

    /// Writes a valid data pack folder (one JSON file) and returns it.
    fn write_pack(parent: &Path, id: &str, version: &str, extra: &str) -> PathBuf {
        let dir = parent.join(format!("src-{id}-{version}"));
        std::fs::create_dir_all(&dir).unwrap();
        let data = format!("{{\"places\":[\"{id}\"]}}");
        std::fs::write(dir.join("places.json"), &data).unwrap();
        let manifest = format!(
            r#"{{
  "pack_format_version": 1,
  "id": "{id}",
  "name": "{id} places",
  "version": "{version}",
  "category": "historical-places",
  "author": "Lineage tests",
  "license": "CC-BY-4.0",
  "attribution": "Test Gazetteer Project",
  {extra}
  "files": [{{"path": "places.json", "sha256": "{}", "size": {}}}]
}}"#,
            lineage_core::sha256_hex(data.as_bytes()),
            data.len()
        );
        std::fs::write(dir.join("manifest.json"), manifest).unwrap();
        dir
    }

    /// Runs frames until the Data Packs… modal stops moving (it re-centres
    /// over a few frames after its content changes size).
    fn settle_packs(app: &mut LineageApp, ctx: &egui::Context) {
        let mut last = None;
        for _ in 0..20 {
            run_frame(app, ctx, vec![]);
            let now = app.packs_layout.done;
            if now.is_some() && now == last {
                return;
            }
            last = now;
        }
        panic!("the Data Packs dialog never settled");
    }

    fn pack_rect(list: &[(String, Rect)], id: &str) -> Rect {
        list.iter()
            .find(|(i, _)| i == id)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("{id} drawn"))
    }

    fn pack_status(app: &LineageApp, id: &str) -> String {
        app.packs_layout
            .statuses
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| panic!("{id} status drawn"))
    }

    #[test]
    fn data_packs_dialog_installs_toggles_and_removes_packs() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let mut app = LineageApp::new(None);
        app.set_default_pack_dir(Some(store.clone()));
        let ctx = egui::Context::default();

        dispatch_frame(&mut app, &ctx, MenuAction::DataPacks);
        assert!(app.show_packs);
        assert!(app.modal_open(), "a modal dialog");
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.packs_layout.toggles.is_empty(), "nothing installed");
        assert!(
            app.packs_layout.install.is_some(),
            "Install from Folder… shown"
        );
        assert!(
            app.packs_layout.choose_dir.is_some(),
            "folder can be changed"
        );

        app.install_pack_from(&write_pack(tmp.path(), "kent", "1.0.0", ""));
        assert_eq!(
            app.pack_message.as_deref(),
            Some("Installed “kent places” 1.0.0")
        );
        assert!(store.join("kent/manifest.json").exists());
        settle_packs(&mut app, &ctx);
        assert_eq!(pack_status(&app, "kent"), "✔ Verified · disabled");

        let r = pack_rect(&app.packs_layout.toggles, "kent");
        click_at(&mut app, &ctx, r.center());
        assert!(app.packs.is_active("kent"), "ticking enables");
        assert_eq!(pack_status(&app, "kent"), "✔ Verified · enabled");
        assert!(app.show_packs, "dialog stays open");

        // Updating keeps it enabled.
        app.install_pack_from(&write_pack(tmp.path(), "kent", "1.1.0", ""));
        assert_eq!(
            app.pack_message.as_deref(),
            Some("Updated “kent places” from 1.0.0 to 1.1.0")
        );
        assert!(app.packs.is_active("kent"));

        // A bad pack is refused with the reason, nothing else changes.
        let bad = write_pack(tmp.path(), "evil", "1.0.0", "");
        std::fs::write(bad.join("run.sh"), b"#!/bin/sh").unwrap();
        app.install_pack_from(&bad);
        let msg = app.pack_message.clone().unwrap();
        assert!(msg.starts_with("Could not install the pack:"), "{msg}");
        assert!(msg.contains("run.sh"), "{msg}");
        assert!(app.packs.get("evil").is_none());

        settle_packs(&mut app, &ctx);
        let r = pack_rect(&app.packs_layout.toggles, "kent");
        click_at(&mut app, &ctx, r.center());
        assert!(!app.packs.is_active("kent"), "unticking disables");
        settle_packs(&mut app, &ctx);

        // Remove asks first.
        let r = pack_rect(&app.packs_layout.removes, "kent");
        click_at(&mut app, &ctx, r.center());
        assert_eq!(app.confirm_pack_remove.as_deref(), Some("kent"));
        assert!(store.join("kent").exists(), "not yet removed");
        settle_packs(&mut app, &ctx);
        let r = app.packs_layout.confirm_remove.expect("confirm shown");
        click_at(&mut app, &ctx, r.center());
        assert!(!store.join("kent").exists(), "removed");
        assert!(app.packs.get("kent").is_none());
        assert_eq!(app.status, "Removed “kent”");

        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert!(!app.show_packs, "Escape closes it");

        app.ribbon.tab = RibbonTab::View;
        run_frame(&mut app, &ctx, vec![]);
        click_item(&mut app, &ctx, "Data Packs…");
        assert!(app.show_packs, "the ribbon opens it too");
    }

    #[test]
    fn data_packs_dialog_shows_integrity_compatibility_and_dependencies() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let mut app = LineageApp::new(None);
        app.set_default_pack_dir(Some(store.clone()));
        app.install_pack_from(&write_pack(tmp.path(), "base", "1.0.0", ""));
        app.install_pack_from(&write_pack(
            tmp.path(),
            "kent",
            "1.0.0",
            r#""dependencies": [{"id": "base"}],"#,
        ));
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::DataPacks);
        settle_packs(&mut app, &ctx);
        // Enabling pulls in the dependency.
        let r = pack_rect(&app.packs_layout.toggles, "kent");
        click_at(&mut app, &ctx, r.center());
        assert!(app.packs.is_active("kent") && app.packs.is_active("base"));
        assert_eq!(
            app.pack_message.as_deref(),
            Some("Enabled kent places (and base)")
        );

        // Tampering is detected on the next check; the dependent drops out.
        std::fs::write(store.join("base/places.json"), b"{\"places\":[\"evil\"]}").unwrap();
        app.refresh_packs();
        run_frame(&mut app, &ctx, vec![]);
        let base = pack_status(&app, "base");
        assert!(base.starts_with("⚠ Integrity check failed"), "{base}");
        let kent = pack_status(&app, "kent");
        assert!(kent.starts_with("⚠ Enabled but inactive: needs"), "{kent}");
        assert!(!app.packs.is_active("kent"));

        // A pack for a future Lineage is flagged as incompatible.
        let future = tmp.path().join("future");
        std::fs::create_dir_all(&future).unwrap();
        let src = write_pack(
            &future,
            "future",
            "1.0.0",
            r#""min_app_version": "99.0.0","#,
        );
        app.install_pack_from(&src);
        assert!(app
            .pack_message
            .as_deref()
            .unwrap()
            .contains("needs Lineage 99.0.0"));
        // ... also when it was copied into the folder by hand.
        let hand = store.join("future");
        std::fs::create_dir_all(&hand).unwrap();
        for f in ["manifest.json", "places.json"] {
            std::fs::copy(src.join(f), hand.join(f)).unwrap();
        }
        app.refresh_packs();
        settle_packs(&mut app, &ctx);
        let status = pack_status(&app, "future");
        assert!(status.starts_with("⚠ Incompatible"), "{status}");
        // Broken packs can not be switched on.
        let r = pack_rect(&app.packs_layout.toggles, "future");
        click_at(&mut app, &ctx, r.center());
        assert!(!app.packs.is_requested("future"));
    }

    #[test]
    fn data_pack_preferences_persist_with_the_folder() {
        #[derive(Default)]
        struct Mem(std::collections::HashMap<String, String>);
        impl eframe::Storage for Mem {
            fn get_string(&self, key: &str) -> Option<String> {
                self.0.get(key).cloned()
            }
            fn set_string(&mut self, key: &str, value: String) {
                self.0.insert(key.to_owned(), value);
            }
            fn remove_string(&mut self, key: &str) {
                self.0.remove(key);
            }
            fn flush(&mut self) {}
        }
        let tmp = tempfile::tempdir().unwrap();
        let default_dir = tmp.path().join("default");
        let custom = tmp.path().join("custom");
        let mut app = LineageApp::new(None);
        let mut mem = Mem::default();
        eframe::App::save(&mut app, &mut mem);
        assert_eq!(mem.0[PACKS_KEY], "", "nothing enabled by default");
        assert_eq!(mem.0[PACK_DIR_KEY], "", "default folder");
        assert_eq!(app.pack_dir(), None, "no folder until start-up sets one");

        app.set_default_pack_dir(Some(default_dir.clone()));
        assert_eq!(app.pack_dir(), Some(default_dir.as_path()));
        app.set_custom_pack_dir(Some(custom.clone()));
        app.install_pack_from(&write_pack(tmp.path(), "kent", "1.0.0", ""));
        assert!(
            custom.join("kent").exists(),
            "installed into the chosen folder"
        );
        assert!(!default_dir.exists(), "the default folder is untouched");
        app.set_pack_enabled("kent", true);
        eframe::App::save(&mut app, &mut mem);
        assert_eq!(mem.0[PACKS_KEY], "kent");
        assert_eq!(mem.0[PACK_DIR_KEY], custom.to_string_lossy());

        // A restart (same order as main.rs) restores both.
        let mut next = LineageApp::new(None);
        next.set_default_pack_dir(Some(default_dir.clone()));
        next.set_pack_dir_from_storage(&mem.0[PACK_DIR_KEY]);
        next.set_enabled_packs_from_storage(&mem.0[PACKS_KEY]);
        next.refresh_packs();
        assert_eq!(next.pack_dir(), Some(custom.as_path()));
        assert!(next.packs.is_active("kent"));

        // Back to the default folder: kent is not there, but stays enabled
        // in the preference for when the folder changes back.
        next.set_custom_pack_dir(None);
        assert_eq!(next.pack_dir(), Some(default_dir.as_path()));
        assert!(!next.packs.is_active("kent"));
        let ctx = egui::Context::default();
        dispatch_frame(&mut next, &ctx, MenuAction::DataPacks);
        run_frame(&mut next, &ctx, vec![]);
        eframe::App::save(&mut next, &mut mem);
        assert_eq!(mem.0[PACKS_KEY], "kent");
        assert_eq!(mem.0[PACK_DIR_KEY], "");

        // Junk in storage never breaks start-up.
        let mut junk = LineageApp::new(None);
        junk.set_enabled_packs_from_storage(" kent ,,Bad Id,../../x");
        junk.set_pack_dir_from_storage("   ");
        junk.refresh_packs();
        assert_eq!(junk.enabled_packs_for_storage(), "kent");
        assert_eq!(junk.pack_dir(), None);
        junk.install_pack_from(&write_pack(tmp.path(), "other", "1.0.0", ""));
        assert_eq!(
            junk.pack_message.as_deref(),
            Some("Choose a data packs folder first")
        );
        dispatch_frame(&mut junk, &ctx, MenuAction::DataPacks);
        run_frame(&mut junk, &ctx, vec![]);
    }

    #[test]
    fn data_packs_are_reachable_and_fit_at_the_minimum_width() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = LineageApp::new(None);
        app.set_default_pack_dir(Some(tmp.path().join("store")));
        for i in 0..6 {
            let src = write_pack(tmp.path(), &format!("pack{i}"), "1.0.0", "");
            app.install_pack_from(&src);
        }
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::View;
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        let r = scroll_ribbon_to(&mut app, &ctx, "Data Packs…");
        assert!(window.contains_rect(r), "Data Packs… reachable at 640px");
        narrow_click(&mut app, &ctx, r.center());
        assert!(app.show_packs, "works once scrolled to");
        narrow_frame(&mut app, &ctx, vec![]);
        let l = app.packs_layout.clone();
        let viewport = l.viewport.expect("pack list scrolls");
        assert!(window.contains_rect(viewport), "list inside the window");
        let done = l.done.expect("Done drawn");
        assert!(window.contains_rect(done), "Done inside the window");
        assert!(window.contains_rect(l.install.unwrap()), "Install inside");
        assert_eq!(l.toggles.len(), 6, "every pack listed");
        // The last pack's switch can be scrolled to and used.
        let mut last = pack_rect(&app.packs_layout.toggles, "pack5");
        for _ in 0..100 {
            if viewport.contains_rect(last) {
                break;
            }
            narrow_frame(
                &mut app,
                &ctx,
                vec![
                    egui::Event::PointerMoved(viewport.center()),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, -40.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            last = pack_rect(&app.packs_layout.toggles, "pack5");
        }
        // Let smooth scrolling settle before clicking.
        for _ in 0..20 {
            narrow_frame(&mut app, &ctx, vec![]);
        }
        let last = pack_rect(&app.packs_layout.toggles, "pack5");
        assert!(viewport.contains_rect(last), "last pack scrolled into view");
        narrow_click(&mut app, &ctx, last.center());
        assert!(app.packs.is_active("pack5"));
        let done = app.packs_layout.done.unwrap();
        narrow_click(&mut app, &ctx, done.center());
        assert!(!app.show_packs, "Done closes it");
    }

    #[test]
    fn private_copy_is_reachable_and_fits_at_the_minimum_width() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        app.ribbon.tab = RibbonTab::Data;
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        let r = scroll_ribbon_to(&mut app, &ctx, "Private Copy…");
        assert!(window.contains_rect(r), "Private Copy… reachable at 640px");
        narrow_click(&mut app, &ctx, r.center());
        assert!(app.privacy_export.is_some(), "the ribbon opens the dialog");
        assert!(app.modal_open(), "the dialog is modal");
    }

    #[test]
    fn private_copy_opens_from_the_menu_and_blocks_other_commands() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::ExportPrivate);
        assert!(app.privacy_export.is_some());
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        let snap = app
            .privacy_export
            .as_ref()
            .and_then(|d| d.snapshot.as_ref())
            .expect("the preview is built while the dialog is open");
        assert_eq!(snap.report.people, 0, "an empty tree has nobody to hide");
        app.dispatch(&ctx, MenuAction::Modules);
        assert!(!app.show_modules, "other commands wait for the dialog");
    }

    #[test]
    fn private_copy_writes_a_copy_and_leaves_the_tree_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = lineage_core::TreeDocument::new();
        let ada = doc
            .add_person(lineage_core::PersonData {
                birth: "1990".into(),
                ..lineage_core::PersonData::named("Ada Lovelace")
            })
            .unwrap();
        let grandpa = doc
            .add_person(lineage_core::PersonData {
                birth: "1850".into(),
                death: "1920".into(),
                ..lineage_core::PersonData::named("Grandpa Deceased")
            })
            .unwrap();
        doc.link_parent(grandpa, ada).unwrap();
        let open = dir.path().join(format!("family.{FILE_EXTENSION}"));
        lineage_core::save(&doc, &open).unwrap();
        let before = std::fs::read(&open).unwrap();

        let mut app = LineageApp::new(None);
        app.open_path(&open);
        assert_eq!(app.doc, doc, "loaded as stored");

        let dialog = crate::privacy_export::PrivacyExportDialog::new();
        let copy = dir.path().join("family-private.ged");
        assert!(app.privacy_export_to(&dialog, &copy));
        let text = std::fs::read_to_string(&copy).unwrap();
        assert!(
            !text.contains("Ada Lovelace"),
            "the living name is left out"
        );
        // GEDCOM writes the surname between slashes: `Grandpa /Deceased/`.
        assert!(text.contains("Grandpa"), "the deceased stay");
        assert_eq!(
            std::fs::read(&open).unwrap(),
            before,
            "the .lineage file is untouched"
        );
        assert_eq!(app.doc, doc, "the open tree is untouched");

        // The open .lineage file is refused whatever the format.
        let mut svg = crate::privacy_export::PrivacyExportDialog::new();
        svg.choice = crate::privacy_export::ExportChoice::Svg;
        assert!(!app.privacy_export_to(&svg, &open));
        assert!(app.error.is_some(), "the refusal is explained");
        assert_eq!(std::fs::read(&open).unwrap(), before);
    }

    #[test]
    fn dynasty_fields_survive_open_edit_and_save_while_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let (doc, d) = dynasty_doc();
        let original = dir.path().join(format!("royal.{FILE_EXTENSION}"));
        lineage_core::save(&doc, &original).unwrap();
        let original_bytes = std::fs::read(&original).unwrap();

        let mut app = LineageApp::new(None);
        assert!(!app.modules.is_enabled(dynasty::ID));
        app.open_path(&original);
        assert_eq!(app.doc, doc, "loaded as stored");
        app.selected = Some(d.king);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);

        // Saving unchanged writes the same bytes.
        let same = dir.path().join(format!("same.{FILE_EXTENSION}"));
        assert!(app.save_to(&same));
        assert_eq!(std::fs::read(&same).unwrap(), original_bytes);

        // Editing other fields of a ruler keeps house, title and ruler.
        type_into(&mut app, d.king, TextField::Notes, "Burghal Hidage");
        app.end_text_edit();
        let edited = dir.path().join(format!("edited.{FILE_EXTENSION}"));
        assert!(app.save_to(&edited));
        let back = lineage_core::load(&edited).unwrap();
        for p in doc.people() {
            let q = &back.person(p.id).unwrap().data;
            assert_eq!(
                (&q.house, &q.title, q.is_ruler),
                (&p.data.house, &p.data.title, p.data.is_ruler),
                "{}",
                p.display_name()
            );
        }
        assert_eq!(back.person(d.king).unwrap().data.notes, "Burghal Hidage");
    }

    #[test]
    fn image_exports_follow_the_dynasty_module() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = dynasty_app_default_modules();
        let plain = dir.path().join("plain.svg");
        assert!(app.image_export_to(&plain), "{:?}", app.error);
        let svg = std::fs::read_to_string(&plain).unwrap();
        assert!(!svg.contains("house-bar") && !svg.contains("ruler-crown"));
        assert!(!svg.contains("King of Wessex"));
        app.set_module_enabled(dynasty::ID, true);
        let full = dir.path().join("full.svg");
        assert!(app.image_export_to(&full), "{:?}", app.error);
        let svg = std::fs::read_to_string(&full).unwrap();
        assert!(svg.contains("house-bar") && svg.contains("ruler-crown"));
        assert!(svg.contains("King of Wessex"));
    }

    #[test]
    fn view_settings_keep_legacy_files_byte_identical() {
        let old = r#"{
  "format": "lineage",
  "version": 2,
  "next_id": 1,
  "people": [
    {
      "id": 1,
      "name": "A",
      "birth": "1900",
      "death": "",
      "notes": ""
    }
  ],
  "parent_child": [],
  "partners": []
}"#;
        let mut app = LineageApp::new(None);
        app.replace_document(lineage_core::file::from_json(old).unwrap(), None);
        let ctx = egui::Context::default();
        app.toggle_succession();
        app.selected = Some(PersonId(1));
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(lineage_core::file::to_json(&app.doc), old);
        // Ticking and unticking the ruler box leaves it identical too.
        app.set_ruler(PersonId(1), true);
        assert!(lineage_core::file::to_json(&app.doc).contains("is_ruler"));
        app.set_ruler(PersonId(1), false);
        assert_eq!(lineage_core::file::to_json(&app.doc), old);
    }

    #[test]
    fn dynasty_marks_render_in_both_themes() {
        for theme in [Theme::Light, Theme::Dark] {
            let (mut app, d) = dynasty_app();
            app.theme = theme;
            app.succession = true;
            let ctx = egui::Context::default();
            run_frame(&mut app, &ctx, vec![]);
            run_frame(&mut app, &ctx, vec![]);
            let pal = theme.palette();
            let bar = app
                .canvas_layout
                .house_bars
                .iter()
                .find(|b| b.0 == d.king)
                .unwrap()
                .2;
            assert!(pal.house_accents.contains(&bar), "{theme:?} palette used");
            assert!(crate::theme::contrast(bar, pal.card_fill) >= 3.0);
            assert!(crate::theme::contrast(pal.crown, pal.card_fill) >= 3.0);
            assert!(!app.canvas_layout.succession_cards.is_empty());
        }
    }

    #[test]
    fn subtitle_colour_is_readable_on_every_card_state() {
        for theme in [Theme::Light, Theme::Dark] {
            let pal = theme.palette();
            for (fill, selected, what) in [
                (pal.card_fill, false, "plain"),
                (pal.card_hover, false, "hovered"),
                (pal.card_selected, true, "selected"),
            ] {
                let c = crate::theme::contrast(subtitle_color(pal, selected), fill);
                assert!(c >= 4.5, "{theme:?} {what} subtitle: {c:.2}");
            }
        }
    }

    #[test]
    fn typing_a_house_refreshes_an_active_house_filter() {
        let (mut app, d) = dynasty_app();
        let ctx = egui::Context::default();
        app.set_house_filter(Some("Mercia".into()));
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(shown(&app), ids(&[d.wife, d.prince, d.offa]));
        // The commoner joins Mercia by typing: shown at once.
        type_into(&mut app, d.commoner, TextField::House, "Mercia");
        run_frame(&mut app, &ctx, vec![]);
        assert!(shown(&app).contains(&d.commoner), "new member shown");
        app.end_text_edit();
        // Undo / redo of the typing update the filtered view too.
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert!(!shown(&app).contains(&d.commoner), "undo hides again");
        app.redo();
        run_frame(&mut app, &ctx, vec![]);
        assert!(shown(&app).contains(&d.commoner), "redo shows again");
        // Renaming a member out of the house hides them (and their
        // married-in partner if no other member holds them).
        type_into(&mut app, d.offa, TextField::House, "x");
        run_frame(&mut app, &ctx, vec![]);
        assert!(!shown(&app).contains(&d.offa), "renamed member hidden");
        app.end_text_edit();
        assert_eq!(app.house_filter.as_deref(), Some("Mercia"));
    }

    #[test]
    fn renaming_the_last_member_clears_the_house_filter() {
        let (mut app, d) = dynasty_app();
        let ctx = egui::Context::default();
        app.set_house_filter(Some("Wessex".into()));
        run_frame(&mut app, &ctx, vec![]);
        for id in [d.king, d.prince, d.grandson] {
            let mut data = data_of(&app, id);
            data.house = "Normandy".into();
            app.edit_text(id, TextField::House, data);
            app.end_text_edit();
            run_frame(&mut app, &ctx, vec![]);
        }
        assert_eq!(app.house_filter, None, "filter dropped once empty");
        assert!(app.status.contains("Wessex"), "{}", app.status);
        assert_eq!(shown(&app).len(), app.doc.len(), "everyone shown");
        // Undo brings Wessex back, but the filter stays off.
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(data_of(&app, d.grandson).house, "Wessex");
        assert_eq!(shown(&app).len(), app.doc.len());
    }

    // ----- gazetteer packs -------------------------------------------------

    /// Copies a gazetteer fixture pack of lineage-core into `parent` (with
    /// LF line endings, which its checksums are of).
    fn gazetteer_fixture(parent: &Path, id: &str) -> PathBuf {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../lineage-core/tests/fixtures/gazetteer_packs")
            .join(id);
        let dir = parent.join(format!("src-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let text = std::fs::read_to_string(entry.path())
                .unwrap()
                .replace("\r\n", "\n");
            std::fs::write(dir.join(entry.file_name()), text).unwrap();
        }
        dir
    }

    fn place_texts(app: &mut LineageApp, query: &str) -> Vec<String> {
        app.place_completer()
            .suggest(query)
            .into_iter()
            .map(|s| s.text)
            .collect()
    }

    /// Place suggestion descriptions stay short: abbreviated kind, no pack
    /// name on every row.
    #[test]
    fn pack_place_descriptions_are_concise() {
        assert_eq!(short_place_kind("census-designated place"), "CDP");
        assert_eq!(short_place_kind("city"), "city");
        assert_eq!(short_place_kind("county"), "county");
        assert_eq!(short_place_kind("parish"), "parish");
    }

    /// With the shipped US packs enabled, typing "Crockett" into the narrow
    /// Inspector's Birth place shows the California and Texas places, each
    /// with its county, and the counties as one-line rows inside the popup, instead of the first
    /// name wrapped letter by letter and filling the whole popup.
    #[test]
    fn shipped_pack_suggestions_render_on_one_line_each() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_person();
        app.set_default_pack_dir(Some(tmp.path().join("store")));
        let packs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
        for id in ["us-counties", "us-populated-places"] {
            app.install_pack_from(&packs.join(id));
            assert!(app.packs.get(id).unwrap().status.is_usable(), "{id}");
            app.set_pack_enabled(id, true);
        }
        let s = app.place_completer().suggest("Crockett");
        let ca = s
            .iter()
            .find(|s| s.text == "Crockett, Contra Costa County, California, United States")
            .expect("Crockett, Contra Costa County, California suggested");
        assert_eq!(place_suggestion_description(ca).as_deref(), Some("CDP"));
        let tx = s
            .iter()
            .find(|s| s.text == "Crockett, Houston County, Texas, United States")
            .expect("Crockett, Houston County, Texas suggested");
        assert_eq!(place_suggestion_description(tx).as_deref(), Some("city"));
        for county_less in ["Crockett, California", "Crockett, Texas"] {
            assert!(
                !s.iter().any(|s| s.text.starts_with(county_less)),
                "no county-less {county_less}"
            );
        }

        let ctx = egui::Context::default();
        app.selected = Some(a);
        typed_place(&mut app, &ctx, TextField::BirthPlace, "Crockett");
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0))),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| app.frame_ui(ui));
        let popup = popup_rect(&ctx, TextField::BirthPlace).expect("popup open");
        let field = ctx
            .read_response(TextField::BirthPlace.widget_id())
            .expect("field shown")
            .rect;
        assert!(
            field.width() < 300.0,
            "the Inspector field is narrow: {field:?}"
        );
        // Every suggestion label painted in the popup, with its row count
        // and its visible (clipped) rect.
        let labels: Vec<(String, usize, Rect)> = out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => {
                    let rect = t.visual_bounding_rect().intersect(c.clip_rect);
                    popup
                        .contains_rect(rect)
                        .then(|| (t.galley.text().to_owned(), t.galley.rows.len(), rect))
                }
                _ => None,
            })
            .collect();
        let row_height = ctx.fonts_mut(|f| f.row_height(&egui::FontId::proportional(14.0)));
        for want in [
            "Crockett, Contra Costa County, California, United States",
            "Crockett, Houston County, Texas, United States",
            "Crockett County, Tennessee",
            "Crockett County, Texas",
        ] {
            let (text, rows, rect) = labels
                .iter()
                .find(|(t, _, _)| t.starts_with(want))
                .unwrap_or_else(|| panic!("{want} visible in the popup: {labels:#?}"));
            assert_eq!(*rows, 1, "{text} on one line");
            assert!(rect.height() <= 2.0 * row_height, "{text}: {rect:?}");
            assert!(rect.width() > 100.0, "{text} not squeezed: {rect:?}");
        }
        assert!(popup.width() > field.width(), "popup grew past the field");
        assert!(popup.right() <= 1200.0, "popup stays on screen: {popup:?}");
    }

    #[test]
    fn enabled_gazetteer_packs_feed_place_autocomplete() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_person();
        app.set_default_pack_dir(Some(tmp.path().join("store")));
        app.install_pack_from(&gazetteer_fixture(tmp.path(), "regional-historical-sample"));
        let id = "regional-historical-sample";
        assert!(app.packs.get(id).unwrap().status.is_usable());
        let spb = "Saint Petersburg, Russia".to_owned();
        assert!(
            !place_texts(&mut app, "leningr").contains(&spb),
            "not enabled yet"
        );
        assert_eq!(app.gazetteer.load_count(), 0, "nothing loaded");

        app.set_pack_enabled(id, true);
        assert_eq!(place_texts(&mut app, "leningr")[0], spb);
        assert_eq!(app.gazetteer.load_count(), 1);
        let s = app.place_completer().suggest("constantinople");
        assert_eq!(s[0].text, "Istanbul, Turkey");
        assert_eq!(
            place_suggestion_description(&s[0]).as_deref(),
            Some("as “Constantinople” · city")
        );

        // End to end through the place field: type an old name, Tab accepts
        // the current one.
        let ctx = egui::Context::default();
        app.selected = Some(a);
        typed_place(&mut app, &ctx, TextField::BirthPlace, "leningr");
        assert!(
            popup_rect(&ctx, TextField::BirthPlace).is_some(),
            "popup open"
        );
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_eq!(birth_place(&app, a), "Saint Petersburg, Russia");
        // Frames do not reload the pack.
        for _ in 0..3 {
            run_frame(&mut app, &ctx, vec![]);
        }
        assert_eq!(app.gazetteer.load_count(), 1);

        // Disabling falls back to the built-in gazetteer at once.
        app.set_pack_enabled(id, false);
        assert!(!place_texts(&mut app, "leningr").contains(&spb));
        assert_eq!(
            place_texts(&mut app, "saint petersb")[0],
            "Saint Petersburg, Russia",
            "the base gazetteer still has the current name"
        );
        app.set_pack_enabled(id, true);
        let gdansk = "Gdańsk, Pomeranian Voivodeship, Poland".to_owned();
        assert_eq!(place_texts(&mut app, "danzig")[0], gdansk);
        // Removing it too.
        app.remove_pack(id);
        assert!(!place_texts(&mut app, "danzig").contains(&gdansk));
    }

    #[test]
    fn broken_gazetteer_packs_fall_back_with_a_clear_status() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let mut app = LineageApp::new(None);
        app.set_default_pack_dir(Some(store.clone()));
        app.install_pack_from(&gazetteer_fixture(tmp.path(), "us-counties-sample"));
        app.install_pack_from(&gazetteer_fixture(tmp.path(), "regional-historical-sample"));
        app.set_pack_enabled("us-counties-sample", true);
        app.set_pack_enabled("regional-historical-sample", true);

        // The dialog shows what each pack adds.
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::DataPacks);
        settle_packs(&mut app, &ctx);
        let line = |app: &LineageApp, id: &str| {
            app.packs_layout
                .gazetteer
                .iter()
                .find(|(i, _)| i == id)
                .map(|(_, l)| l.clone())
        };
        assert_eq!(
            line(&app, "us-counties-sample").as_deref(),
            Some(
                "11 places in place suggestions · Dataset: US Census Gazetteer (sample) 2023.1 \
                 (US Census Bureau Gazetteer Files (public domain))"
            )
        );
        assert!(line(&app, "regional-historical-sample")
            .unwrap()
            .starts_with("10 places"));

        // Valid pack, unreadable place data: suggestions keep working
        // without it and the problem is reported once.
        let data = br#"{"gazetteer_format": 7, "entries": []}"#;
        let src = tmp.path().join("src-future");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("places.json"), data).unwrap();
        std::fs::write(
            src.join("manifest.json"),
            format!(
                r#"{{"pack_format_version": 1, "id": "future-gazetteer", "name": "Future places",
                    "version": "1.0.0", "category": "gazetteer", "author": "Tests",
                    "license": "CC0-1.0", "files": [{{"path": "places.json",
                    "sha256": "{}", "size": {}}}]}}"#,
                lineage_core::sha256_hex(data),
                data.len()
            ),
        )
        .unwrap();
        app.install_pack_from(&src);
        app.set_pack_enabled("future-gazetteer", true);
        assert!(app.packs.is_active("future-gazetteer"));
        assert_eq!(
            place_texts(&mut app, "ottumwa")[0],
            "Ottumwa, Wapello County, Iowa, United States"
        );
        assert!(
            app.status
                .contains("Gazetteer pack “Future places” could not be used")
                && app.status.contains("format 7"),
            "{}",
            app.status
        );
        app.status.clear();
        place_texts(&mut app, "ottumw");
        assert!(app.status.is_empty(), "reported once");
        settle_packs(&mut app, &ctx);
        let warn = line(&app, "future-gazetteer").unwrap();
        assert!(
            warn.starts_with("⚠ Place data not used") && warn.contains("built-in gazetteer"),
            "{warn}"
        );

        // A damaged installed file: the re-scan disables the pack, the
        // other suggestions stay.
        std::fs::write(store.join("us-counties-sample/places.json"), b"{}").unwrap();
        app.refresh_packs();
        assert!(!app.packs.is_active("us-counties-sample"));
        assert!(!place_texts(&mut app, "ottumwa")
            .iter()
            .any(|t| t.contains("Wapello")));
        assert_eq!(place_texts(&mut app, "reval")[0], "Tallinn, Estonia");
        assert_eq!(
            place_texts(&mut app, "chicago, il")[0],
            "Chicago, Cook County, Illinois, United States"
        );
    }

    #[test]
    fn refreshing_packs_retries_a_gazetteer_pack_that_failed_to_read() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let mut app = LineageApp::new(None);
        app.set_default_pack_dir(Some(store.clone()));
        let id = "regional-historical-sample";
        app.install_pack_from(&gazetteer_fixture(tmp.path(), id));
        app.set_pack_enabled(id, true);
        let file = store.join(id).join("places.json");
        let good = std::fs::read(&file).unwrap();

        // Damaged after the scan, before the first place lookup.
        std::fs::write(&file, b"{}").unwrap();
        let tallinn = "Tallinn, Estonia".to_owned();
        assert!(!place_texts(&mut app, "reval").contains(&tallinn));
        assert!(app.status.contains("could not be used"), "{}", app.status);

        // Repaired with the original bytes: same manifest, same signature,
        // but the re-scan (as the dialog's Refresh does) reads it again.
        std::fs::write(&file, &good).unwrap();
        app.refresh_packs();
        assert!(app.packs.is_active(id));
        assert_eq!(place_texts(&mut app, "reval")[0], tallinn);
        assert!(app.place_gazetteer().errors.is_empty());
    }

    // ----- Validate Tree ----------------------------------------------------

    fn dated(name: &str, birth: &str, death: &str) -> PersonData {
        PersonData {
            birth: birth.into(),
            death: death.into(),
            ..PersonData::named(name)
        }
    }

    /// Grandma → Mom → Kid (Kid dies before being born) plus a Loner.
    fn validation_app() -> (LineageApp, [PersonId; 4], egui::Context) {
        let mut d = TreeDocument::new();
        let grandma = d.add_person(dated("Grandma", "1850", "1920")).unwrap();
        let mom = d.add_child(grandma, dated("Mom", "1880", "1950")).unwrap();
        let kid = d.add_child(mom, dated("Kid", "1910", "1900")).unwrap();
        let loner = d.add_person(dated("Loner", "", "")).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        (app, [grandma, mom, kid, loner], ctx)
    }

    fn validation_kinds(app: &LineageApp) -> Vec<lineage_core::IssueKind> {
        app.validation_report()
            .expect("report")
            .issues
            .iter()
            .map(|i| i.kind)
            .collect()
    }

    #[test]
    fn validate_tree_opens_from_the_menu_with_counts_and_changes_nothing() {
        use lineage_core::IssueKind as K;
        let (mut app, [_, _, kid, loner], ctx) = validation_app();
        let before = app.doc.clone();
        dispatch_frame(&mut app, &ctx, MenuAction::ValidateTree);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.validation.is_some(), "non-modal window opens");
        let report = app.validation_report().unwrap();
        assert_eq!(report.error_count(), 0);
        assert_eq!(report.warning_count(), 1);
        assert_eq!(report.info_count(), 1);
        assert_eq!(
            validation_kinds(&app),
            [K::DeathBeforeBirth, K::IsolatedPerson]
        );
        assert_eq!(report.issues[0].people, [kid]);
        assert_eq!(report.issues[1].people, [loner]);
        assert_eq!(app.doc, before, "validation never edits the tree");
        assert!(!app.is_modified());
        // Every listed person gets a link.
        let links: Vec<PersonId> = app
            .validation
            .as_ref()
            .unwrap()
            .layout
            .links
            .iter()
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(links, [kid, loner]);
        // The window is non-modal: the canvas still takes commands, and
        // dispatching again keeps the one window.
        dispatch_frame(&mut app, &ctx, MenuAction::ValidateTree);
        assert!(app.validation.is_some());
        // A clean tree says so; dark theme renders too.
        app.set_theme(Theme::Dark);
        app.new_document();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.validation_report().unwrap().issues.is_empty());
        app.close_validation();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.validation.is_none());
    }

    #[test]
    fn clicking_an_issue_selects_and_reveals_the_person() {
        let (mut app, [grandma, _, kid, _], ctx) = validation_app();
        app.toggle_collapsed(grandma);
        run_frame(&mut app, &ctx, vec![]);
        app.refresh_view();
        assert!(
            !app.view.is_visible(kid),
            "kid hidden in a collapsed branch"
        );
        dispatch_frame(&mut app, &ctx, MenuAction::ValidateTree);
        run_frame(&mut app, &ctx, vec![]);
        let (_, r) = *app
            .validation
            .as_ref()
            .unwrap()
            .layout
            .links
            .iter()
            .find(|(id, _)| *id == kid)
            .expect("link to Kid drawn");
        click_at(&mut app, &ctx, r.center());
        assert_eq!(app.selected, Some(kid));
        app.refresh_view();
        assert!(app.view.is_visible(kid), "collapsed branch expanded");
        assert!(!app.collapsed.contains(&grandma));
        assert!(app.validation.is_some(), "window stays open");
    }

    #[test]
    fn severity_filters_hide_and_show_groups() {
        let (mut app, [_, _, kid, loner], ctx) = validation_app();
        dispatch_frame(&mut app, &ctx, MenuAction::ValidateTree);
        run_frame(&mut app, &ctx, vec![]);
        let links = |app: &LineageApp| -> Vec<PersonId> {
            let panel = app.validation.as_ref().unwrap();
            panel.layout.links.iter().map(|(id, _)| *id).collect()
        };
        assert_eq!(links(&app), [kid, loner]);
        let warnings = app.validation.as_ref().unwrap().filters[1].expect("drawn");
        click_at(&mut app, &ctx, warnings.center());
        assert_eq!(app.validation.as_ref().unwrap().shown, [true, false, true]);
        assert_eq!(links(&app), [loner], "warnings hidden");
        let info = app.validation.as_ref().unwrap().filters[2].expect("drawn");
        click_at(&mut app, &ctx, info.center());
        assert!(links(&app).is_empty(), "everything hidden");
        click_at(&mut app, &ctx, warnings.center());
        assert_eq!(links(&app), [kid], "warnings shown again");
        // The counts stay those of the whole report.
        assert_eq!(app.validation_report().unwrap().info_count(), 1);
    }

    #[test]
    fn validation_refreshes_live_when_the_tree_changes() {
        use lineage_core::IssueKind as K;
        let (mut app, [_, mom, kid, loner], ctx) = validation_app();
        dispatch_frame(&mut app, &ctx, MenuAction::ValidateTree);
        run_frame(&mut app, &ctx, vec![]);
        assert!(validation_kinds(&app).contains(&K::DeathBeforeBirth));
        // Fix the death date: the warning disappears without reopening.
        let fixed = dated("Kid", "1910", "1990");
        app.edit_text(kid, TextField::Death, fixed);
        app.end_text_edit();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(validation_kinds(&app), [K::IsolatedPerson]);
        // Linking the loner as a partner connects them.
        app.link_existing(mom, loner, LinkKind::Partner);
        run_frame(&mut app, &ctx, vec![]);
        assert!(validation_kinds(&app).is_empty());
        // Undo brings the note back.
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(validation_kinds(&app), [K::IsolatedPerson]);
        // A deleted person's issues vanish with them.
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert!(validation_kinds(&app).contains(&K::DeathBeforeBirth));
    }

    #[test]
    fn validate_tree_is_reachable_on_the_data_ribbon_at_the_minimum_width() {
        let (mut app, _, ctx) = validation_app();
        app.ribbon.tab = RibbonTab::Data;
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(group_labels(&app), ["GEDCOM", "Export", "Quality"]);
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        let r = scroll_ribbon_to(&mut app, &ctx, "Validate Tree…");
        assert!(window.contains_rect(r), "Validate Tree… reachable at 640px");
        narrow_click(&mut app, &ctx, r.center());
        assert!(app.validation.is_some(), "opens once scrolled to");
        narrow_frame(&mut app, &ctx, vec![]);
        let links = app.validation.as_ref().unwrap().layout.links.clone();
        assert!(!links.is_empty());
        for (_, r) in links {
            assert!(window.contains_rect(r), "issue links inside 640px: {r:?}");
        }
    }

    // ----- Timeline ---------------------------------------------------------

    /// Grandpa → Father (partnered with Mother, married 1878) → Kid, with a
    /// Stranger from another line and an undated Loner. Kid's death is a
    /// range. Returns the people in that order.
    fn timeline_app() -> (LineageApp, [PersonId; 6], egui::Context) {
        let mut d = TreeDocument::new();
        let gp = d.add_person(dated("Grandpa", "Abt 1820", "1890")).unwrap();
        let father = d
            .add_child(gp, dated("Father", "1850", "Bef 1920"))
            .unwrap();
        let mother = d.add_person(dated("Mother", "1855", "1930")).unwrap();
        d.link_partners(father, mother).unwrap();
        d.set_marriage(
            father,
            mother,
            MarriageData {
                date: "1878".into(),
                place: String::new(),
            },
        )
        .unwrap();
        let kid = d
            .add_child(father, dated("Kid", "1902", "Bet 1950 and 1960"))
            .unwrap();
        let loner = d.add_person(PersonData::named("Loner")).unwrap();
        let stranger = d.add_person(dated("Stranger", "1700", "1750")).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        (app, [gp, father, mother, kid, loner, stranger], ctx)
    }

    /// The dated rows of the open timeline, in drawing order.
    fn timeline_rows(app: &LineageApp) -> Vec<PersonId> {
        app.timeline
            .as_ref()
            .and_then(|p| p.data.as_ref())
            .map(|(_, d)| d.rows.iter().map(|r| r.person).collect())
            .unwrap_or_default()
    }

    /// Where the open timeline drew a person's name button and chart area.
    fn timeline_row_rects(app: &LineageApp, id: PersonId) -> (Rect, Rect) {
        let panel = app.timeline.as_ref().expect("timeline open");
        panel
            .layout
            .rows
            .iter()
            .find(|(p, _, _)| *p == id)
            .map(|(_, name, chart)| (*name, *chart))
            .unwrap_or_else(|| panic!("{id:?} drawn as a dated row"))
    }

    fn timeline_scope_rect(app: &LineageApp, scope: TimelineScope) -> Rect {
        app.timeline
            .as_ref()
            .expect("timeline open")
            .layout
            .scopes
            .iter()
            .find(|(s, _)| *s == scope)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("{scope:?} button drawn"))
    }

    fn key_press(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn timeline_opens_from_the_view_menu_and_changes_nothing() {
        let (mut app, [_, father, ..], ctx) = timeline_app();
        app.selected = Some(father);
        let before = app.doc.clone();
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        run_frame(&mut app, &ctx, vec![]);
        let panel = app.timeline.as_ref().expect("non-modal window opens");
        assert_eq!(panel.scope, TimelineScope::SelectedFamily);
        assert_eq!(panel.anchor, Some(father));
        assert_eq!(app.doc, before, "the timeline never edits the tree");
        assert!(!app.is_modified());
        // Opening again keeps the window as the user shaped it.
        app.timeline.as_mut().unwrap().scope = TimelineScope::WholeTree;
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        assert_eq!(
            app.timeline.as_ref().unwrap().scope,
            TimelineScope::WholeTree
        );
        app.close_timeline();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.timeline.is_none());
    }

    #[test]
    fn with_nobody_selected_the_timeline_starts_on_the_whole_tree() {
        let (mut app, _, ctx) = timeline_app();
        app.selected = None;
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        let panel = app.timeline.as_ref().unwrap();
        assert_eq!(panel.scope, TimelineScope::WholeTree);
        assert_eq!(panel.anchor, None);
    }

    #[test]
    fn scopes_switch_and_keep_the_anchor() {
        use TimelineScope as S;
        let (mut app, [gp, father, mother, kid, loner, stranger], ctx) = timeline_app();
        app.selected = Some(father);
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        run_frame(&mut app, &ctx, vec![]);
        // Selected & Family: parent, the anchor, partner and child; no stranger.
        assert_eq!(timeline_rows(&app), [gp, father, mother, kid]);

        let at = timeline_scope_rect(&app, S::Ancestors).center();
        click_at(&mut app, &ctx, at);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.timeline.as_ref().unwrap().scope, S::Ancestors);
        assert_eq!(timeline_rows(&app), [gp, father]);
        assert_eq!(app.timeline.as_ref().unwrap().anchor, Some(father));

        let at = timeline_scope_rect(&app, S::Descendants).center();
        click_at(&mut app, &ctx, at);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(timeline_rows(&app), [father, kid]);

        let at = timeline_scope_rect(&app, S::WholeTree).center();
        click_at(&mut app, &ctx, at);
        run_frame(&mut app, &ctx, vec![]);
        // Whole Tree: everyone dated, by first known year; Loner is undated.
        assert_eq!(timeline_rows(&app), [stranger, gp, father, mother, kid]);
        let undated: Vec<PersonId> = app
            .timeline
            .as_ref()
            .unwrap()
            .layout
            .undated
            .iter()
            .map(|(p, _)| *p)
            .collect();
        assert_eq!(undated, [loner]);
    }

    #[test]
    fn clicking_a_person_selects_them_and_reveals_them_on_the_canvas() {
        let (mut app, [gp, _, _, kid, _, _], ctx) = timeline_app();
        app.toggle_collapsed(gp);
        run_frame(&mut app, &ctx, vec![]);
        app.refresh_view();
        assert!(
            !app.view.is_visible(kid),
            "Kid hidden in a collapsed branch"
        );
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        app.timeline.as_mut().unwrap().scope = TimelineScope::WholeTree;
        run_frame(&mut app, &ctx, vec![]);
        // A click on the bar selects and reveals the person.
        let (_, chart) = timeline_row_rects(&app, kid);
        click_at(&mut app, &ctx, chart.center());
        assert_eq!(app.selected, Some(kid));
        app.refresh_view();
        assert!(app.view.is_visible(kid), "collapsed branch expanded");
        assert!(!app.collapsed.contains(&gp));
        assert!(app.timeline.is_some(), "the window stays open");
        // A click on the name does the same.
        app.toggle_collapsed(gp);
        run_frame(&mut app, &ctx, vec![]);
        let (name, _) = timeline_row_rects(&app, gp);
        click_at(&mut app, &ctx, name.center());
        assert_eq!(app.selected, Some(gp));
    }

    #[test]
    fn arrow_keys_move_between_people_and_enter_selects() {
        let (mut app, [_, _, _, kid, loner, _], ctx) = timeline_app();
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        app.timeline.as_mut().unwrap().scope = TimelineScope::WholeTree;
        run_frame(&mut app, &ctx, vec![]);
        let name_of = |app: &LineageApp, id: PersonId| -> egui::Id {
            app.timeline
                .as_ref()
                .unwrap()
                .layout
                .names
                .iter()
                .find(|(p, _)| *p == id)
                .map(|(_, i)| *i)
                .expect("name drawn")
        };
        // Focus lands on Kid's name, as Tab would leave it.
        let kid_name = name_of(&app, kid);
        ctx.memory_mut(|m| m.request_focus(kid_name));
        run_frame(&mut app, &ctx, vec![]);
        run_frame(&mut app, &ctx, vec![key_press(Key::ArrowDown)]);
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(name_of(&app, loner)),
            "ArrowDown moves to the next name, into the Unknown / undated lane"
        );
        run_frame(&mut app, &ctx, vec![key_press(Key::ArrowUp)]);
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(kid_name),
            "ArrowUp moves back"
        );
        // Enter on the focused name selects that person.
        run_frame(&mut app, &ctx, vec![key_press(Key::Enter)]);
        assert_eq!(app.selected, Some(kid), "Enter selects the focused person");
    }

    #[test]
    fn the_unknown_lane_lists_undated_people_without_drawing_them() {
        let (mut app, [_, _, _, _, loner, _], ctx) = timeline_app();
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        app.timeline.as_mut().unwrap().scope = TimelineScope::WholeTree;
        run_frame(&mut app, &ctx, vec![]);
        let panel = app.timeline.as_ref().unwrap();
        let undated: Vec<PersonId> = panel.layout.undated.iter().map(|(p, _)| *p).collect();
        assert_eq!(undated, [loner]);
        assert!(
            !panel.layout.rows.iter().any(|(p, _, _)| *p == loner),
            "no bar for a person with no dates"
        );
        // The dark theme draws the lane too.
        app.set_theme(Theme::Dark);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.timeline.as_ref().unwrap().layout.undated.len(), 1);
    }

    #[test]
    fn the_timeline_follows_edits_and_undo() {
        let (mut app, [_, _, _, kid, _, _], ctx) = timeline_app();
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        app.timeline.as_mut().unwrap().scope = TimelineScope::WholeTree;
        run_frame(&mut app, &ctx, vec![]);
        assert!(timeline_rows(&app).contains(&kid));
        // Blank Kid's dates: Kid moves to the Unknown / undated lane.
        app.edit_text(kid, TextField::Birth, dated("Kid", "", ""));
        app.end_text_edit();
        run_frame(&mut app, &ctx, vec![]);
        assert!(!timeline_rows(&app).contains(&kid));
        assert!(app
            .timeline
            .as_ref()
            .unwrap()
            .layout
            .undated
            .iter()
            .any(|(p, _)| *p == kid));
        app.undo();
        run_frame(&mut app, &ctx, vec![]);
        assert!(timeline_rows(&app).contains(&kid), "undo brings Kid back");
    }

    #[test]
    fn replacing_the_tree_drops_the_old_anchor() {
        let (mut app, [_, father, ..], ctx) = timeline_app();
        app.selected = Some(father);
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.timeline.as_ref().unwrap().anchor, Some(father));
        app.replace_document(TreeDocument::new(), None);
        run_frame(&mut app, &ctx, vec![]);
        let panel = app.timeline.as_ref().unwrap();
        assert_eq!(panel.anchor, None, "the old id names nobody in a new tree");
        assert!(timeline_rows(&app).is_empty());
    }

    #[test]
    fn timeline_is_reachable_on_the_explore_ribbon_at_the_minimum_width() {
        let (mut app, [_, father, ..], ctx) = timeline_app();
        app.selected = Some(father);
        app.ribbon.tab = RibbonTab::Explore;
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        let window = Rect::from_min_size(Pos2::ZERO, NARROW);
        let r = scroll_ribbon_to(&mut app, &ctx, "Timeline…");
        assert!(window.contains_rect(r), "Timeline… reachable at 640px");
        narrow_click(&mut app, &ctx, r.center());
        assert!(app.timeline.is_some(), "opens once scrolled to");
        assert_eq!(app.timeline.as_ref().unwrap().anchor, Some(father));
    }

    #[test]
    fn timeline_scope_buttons_switch_scope_and_closing_drops_the_window() {
        use TimelineScope as S;
        let (mut app, [gp, father, mother, kid, _, stranger], ctx) = timeline_app();
        app.selected = Some(father);
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        run_frame(&mut app, &ctx, vec![]);
        let steps = [
            (S::Ancestors, vec![gp, father]),
            (S::Descendants, vec![father, kid]),
            (S::WholeTree, vec![stranger, gp, father, mother, kid]),
            (S::SelectedFamily, vec![gp, father, mother, kid]),
        ];
        for (scope, rows) in steps {
            let at = timeline_scope_rect(&app, scope).center();
            click_at(&mut app, &ctx, at);
            run_frame(&mut app, &ctx, vec![]);
            assert_eq!(app.timeline.as_ref().unwrap().scope, scope, "{scope:?}");
            assert_eq!(timeline_rows(&app), rows, "{scope:?} rows");
            assert_eq!(
                app.timeline.as_ref().unwrap().anchor,
                Some(father),
                "scope changes keep the anchor"
            );
        }
        // Closing the window removes it and its state; the next open starts
        // again from the selection (the window's X button uses the same path).
        app.close_timeline();
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.timeline.is_none(), "window gone after close");
        dispatch_frame(&mut app, &ctx, MenuAction::Timeline);
        run_frame(&mut app, &ctx, vec![]);
        let panel = app.timeline.as_ref().unwrap();
        assert_eq!(
            panel.scope,
            S::SelectedFamily,
            "reopened on the default scope"
        );
        assert_eq!(panel.anchor, Some(father));
    }

    #[test]
    fn date_fields_explain_what_their_text_states() {
        assert!(date_hover_text("Abt 1850").contains("Approximate"));
        assert!(date_hover_text("Bef 1900").contains("no earliest date"));
        assert!(date_hover_text("spring 1920").starts_with("\"spring 1920\": Free text"));
        assert!(date_hover_text("@#DJULIAN@ 1700").contains("not converted"));
        assert!(date_hover_text("").starts_with("Type what is known"));
    }

    #[test]
    fn every_person_of_a_large_finding_is_reachable() {
        use lineage_core::IssueKind as K;
        // A main family of 9 and a disconnected branch of 8.
        let mut d = TreeDocument::new();
        let root = d.add_person(PersonData::named("Root")).unwrap();
        for i in 0..8 {
            d.add_child(root, PersonData::named(format!("Main {i}")))
                .unwrap();
        }
        let head = d.add_person(PersonData::named("Branch 0")).unwrap();
        let mut branch = vec![head];
        for i in 1..8 {
            branch.push(
                d.add_child(head, PersonData::named(format!("Branch {i}")))
                    .unwrap(),
            );
        }
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        dispatch_frame(&mut app, &ctx, MenuAction::ValidateTree);
        run_frame(&mut app, &ctx, vec![]);
        let report = app.validation_report().unwrap();
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.issues[0].kind, K::DisconnectedBranch);
        assert_eq!(report.issues[0].people, branch);
        let layout = |app: &LineageApp| app.validation.as_ref().unwrap().layout.clone();
        let linked = |app: &LineageApp| -> Vec<PersonId> {
            layout(app).links.iter().map(|(id, _)| *id).collect()
        };
        assert_eq!(linked(&app), branch[..6], "the first six inline");
        let expander = *layout(&app).expanders.first().expect("Show all drawn");
        click_at(&mut app, &ctx, expander.center());
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(linked(&app), branch, "every person gets a link");
        let last = *branch.last().unwrap();
        let (_, r) = *layout(&app)
            .links
            .iter()
            .find(|(id, _)| *id == last)
            .unwrap();
        click_at(&mut app, &ctx, r.center());
        assert_eq!(app.selected, Some(last), "the 8th person is reachable");
    }

    // ----- first run: welcome card and sample tree --------------------------

    fn welcome_rect(app: &LineageApp, action: WelcomeAction) -> Rect {
        app.welcome_buttons
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, r)| *r)
            .unwrap_or_else(|| panic!("the welcome card shows {action:?}"))
    }

    fn person_named(doc: &TreeDocument, name: &str) -> PersonId {
        doc.people()
            .find(|p| p.data.name == name)
            .map(|p| p.id)
            .unwrap_or_else(|| panic!("no person named {name}"))
    }

    #[test]
    fn welcome_card_offers_every_way_to_start_until_there_are_people() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        for action in [
            WelcomeAction::AddFirstPerson,
            WelcomeAction::Open,
            WelcomeAction::ImportGedcom,
            WelcomeAction::ExploreSample,
            WelcomeAction::Dismiss,
        ] {
            welcome_rect(&app, action);
        }
        let at = welcome_rect(&app, WelcomeAction::AddFirstPerson).center();
        click_at(&mut app, &ctx, at);
        assert_eq!(app.doc.len(), 1, "+ Add First Person adds one person");
        run_frame(&mut app, &ctx, vec![]);
        assert!(
            app.welcome_buttons.is_empty(),
            "the card goes with the first person"
        );
    }

    #[test]
    fn welcome_card_dismiss_leaves_the_plain_empty_prompt() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let at = welcome_rect(&app, WelcomeAction::Dismiss).center();
        click_at(&mut app, &ctx, at);
        assert!(app.welcome_dismissed);
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.welcome_buttons.is_empty(), "dismissed for this session");
        assert!(app.doc.is_empty());
    }

    #[test]
    fn explore_sample_from_the_welcome_card_opens_an_unsaved_buffer() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let at = welcome_rect(&app, WelcomeAction::ExploreSample).center();
        click_at(&mut app, &ctx, at);
        assert!(app.sample_tree);
        assert_eq!(app.doc.len(), 16);
        assert!(app.path.is_none(), "the sample has no file");
        assert!(!app.is_modified(), "opening the sample is not an edit");
        let home = person_named(&app.doc, lineage_core::SAMPLE_HOME_PERSON);
        assert_eq!(app.doc.home_person(), Some(home));
        run_frame(&mut app, &ctx, vec![]);
        assert!(app.welcome_buttons.is_empty());
        app.update_title(&ctx);
        assert!(
            app.title_shown.contains("Sample Tree (unsaved)"),
            "{}",
            app.title_shown
        );
    }

    #[test]
    fn exploring_the_sample_asks_before_discarding_edits() {
        let (mut app, _a) = app_with_person();
        app.request(PendingAction::ExploreSample);
        assert_eq!(app.confirm_discard, Some(PendingAction::ExploreSample));
        assert!(!app.sample_tree);
        assert_eq!(
            app.doc.len(),
            1,
            "the edits are kept until the user decides"
        );
    }

    #[test]
    fn file_menu_explore_sample_is_the_same_command() {
        let ctx = egui::Context::default();
        let mut app = LineageApp::new(None);
        app.dispatch(&ctx, MenuAction::ExploreSample);
        assert!(app.sample_tree);
        assert_eq!(
            MenuAction::from_id("file.explore_sample"),
            Some(MenuAction::ExploreSample)
        );
    }

    #[test]
    fn saving_the_sample_only_ever_writes_the_chosen_file() {
        let dir = tempfile_dir("sample-save");
        let user_file = dir.join("family.lineage");
        let mut mine = TreeDocument::new();
        mine.add_person(PersonData::named("Someone Real")).unwrap();
        lineage_core::save(&mine, &user_file).unwrap();
        let before = std::fs::read(&user_file).unwrap();

        let mut app = LineageApp::new(None);
        app.explore_sample();
        assert!(app.path.is_none(), "Save has no file to write to");
        let chosen = dir.join("sample copy.lineage");
        assert!(app.save_to(&chosen), "Save As writes where the user chose");
        assert!(!app.sample_tree, "a saved copy is an ordinary tree");
        assert_eq!(app.path.as_deref(), Some(chosen.as_path()));
        assert_eq!(
            std::fs::read(&user_file).unwrap(),
            before,
            "user file untouched"
        );
        let reread = lineage_core::load(&chosen).unwrap();
        assert_eq!(reread.len(), 16);
        assert_eq!(
            reread.home_person(),
            Some(person_named(&reread, lineage_core::SAMPLE_HOME_PERSON))
        );
    }

    #[test]
    fn leaving_sample_mode_by_opening_or_making_a_tree() {
        let dir = tempfile_dir("sample-leave");
        let file = dir.join("other.lineage");
        lineage_core::save(&TreeDocument::new(), &file).unwrap();
        let mut app = LineageApp::new(None);
        app.explore_sample();
        app.open_path(&file);
        assert!(!app.sample_tree);
        app.explore_sample();
        app.new_document();
        assert!(!app.sample_tree);
        assert!(app.path.is_none());
    }

    // ----- Home Person ------------------------------------------------------

    #[test]
    fn home_person_is_an_undoable_anchor() {
        let (mut app, a) = app_with_person();
        let start = app.history.undo_len();
        app.set_home_person(Some(a));
        assert_eq!(app.doc.home_person(), Some(a));
        assert_eq!(app.history.undo_len(), start + 1, "one undo step");
        app.set_home_person(Some(a));
        assert_eq!(
            app.history.undo_len(),
            start + 1,
            "the same value records nothing"
        );
        app.undo();
        assert_eq!(app.doc.home_person(), None);
        app.redo();
        assert_eq!(app.doc.home_person(), Some(a));
        app.set_home_person(None);
        app.undo();
        assert_eq!(app.doc.home_person(), Some(a));
        let before = app.history.undo_len();
        app.set_home_person(Some(PersonId(999)));
        assert_eq!(
            app.history.undo_len(),
            before,
            "an unknown person records nothing"
        );
        assert_eq!(app.doc.home_person(), Some(a));
    }

    #[test]
    fn inspector_toggle_sets_and_clears_the_home_person() {
        let (mut app, a) = app_with_person();
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let at = app
            .home_toggle
            .expect("the inspector shows the Home Person toggle")
            .center();
        click_at(&mut app, &ctx, at);
        assert_eq!(app.doc.home_person(), Some(a));
        run_frame(&mut app, &ctx, vec![]);
        let at = app.home_toggle.expect("the toggle now clears").center();
        click_at(&mut app, &ctx, at);
        assert_eq!(app.doc.home_person(), None);
    }

    #[test]
    fn inspector_states_the_relationship_to_the_home_person() {
        let (mut app, t, ctx) = relationship_app();
        app.set_home_person(Some(t.kid));
        assert_eq!(
            app.home_relation_text(t.kid),
            None,
            "no line about the Home Person"
        );
        let headline = lineage_core::find_relationships(&app.doc, t.kid, t.aunt)
            .unwrap()
            .headline();
        let home = app.name_of(t.kid);
        assert_eq!(
            app.home_relation_text(t.aunt),
            Some(format!("Relationship to {home}: {headline}"))
        );
        app.selected = Some(t.aunt);
        run_frame(&mut app, &ctx, vec![]);
        app.set_home_person(Some(t.grandma));
        assert!(
            app.home_relation_text(t.aunt)
                .unwrap()
                .starts_with("Relationship to Grandma:"),
            "the line follows the Home Person"
        );
        app.set_home_person(None);
        assert_eq!(app.home_relation_text(t.aunt), None);
    }

    #[test]
    fn sample_tree_relates_everyone_to_its_home_person() {
        let mut app = LineageApp::new(None);
        app.explore_sample();
        let lars = person_named(&app.doc, "Lars Lindqvist");
        assert_eq!(
            app.home_relation_text(lars),
            Some("Relationship to Juno Hale: Second cousin".into())
        );
    }

    #[test]
    fn go_to_home_selects_shows_and_centres_the_home_person() {
        let (mut app, t, ctx) = relationship_app();
        app.go_to_home();
        assert!(app.status.contains("No Home Person"), "{}", app.status);
        assert_eq!(app.selected, None);
        app.set_home_person(Some(t.kid));
        app.focus = BranchFocus::Ancestors(t.cousin);
        app.layout_dirty = true;
        run_frame(&mut app, &ctx, vec![]);
        app.refresh_view();
        assert!(
            !app.view.is_visible(t.kid),
            "the focus hides the Home Person"
        );
        app.go_to_home();
        assert_eq!(app.selected, Some(t.kid));
        run_frame(&mut app, &ctx, vec![]);
        app.refresh_view();
        assert!(app.view.is_visible(t.kid), "Go to Home brings them back");
    }

    #[test]
    fn home_person_card_is_marked_on_the_canvas() {
        let (mut app, t, ctx) = relationship_app();
        app.set_home_person(Some(t.kid));
        run_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.canvas_layout.home_stars, vec![t.kid]);
    }

    #[test]
    fn relationship_finder_starts_from_the_home_person() {
        let (mut app, t, _ctx) = relationship_app();
        app.set_home_person(Some(t.kid));
        app.selected = Some(t.aunt);
        app.open_relationship_finder();
        assert_eq!(app.relationship.as_ref().unwrap().a, Some(t.kid));
        app.relationship.as_mut().unwrap().a = Some(t.aunt);
        app.open_relationship_finder();
        assert_eq!(
            app.relationship.as_ref().unwrap().a,
            Some(t.aunt),
            "an open window keeps the user's choice"
        );
        app.close_relationship_finder();
        app.set_home_person(None);
        app.open_relationship_finder();
        assert_eq!(
            app.relationship.as_ref().unwrap().a,
            Some(t.aunt),
            "without a Home Person, A is the selection"
        );
    }

    #[test]
    fn welcome_card_fits_inside_the_minimum_window() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        let card = app.welcome_card_rect.expect("the card is drawn");
        assert!(Rect::from_min_size(Pos2::ZERO, NARROW).contains_rect(card));
        for action in [
            WelcomeAction::AddFirstPerson,
            WelcomeAction::Open,
            WelcomeAction::ImportGedcom,
            WelcomeAction::ExploreSample,
            WelcomeAction::Dismiss,
        ] {
            let r = welcome_rect(&app, action);
            assert!(
                card.contains_rect(r),
                "{action:?} {r:?} must sit inside the card {card:?}"
            );
        }
        let at = welcome_rect(&app, WelcomeAction::AddFirstPerson).center();
        narrow_click(&mut app, &ctx, at);
        assert_eq!(app.doc.len(), 1, "the first button works at 640x400");
    }

    #[test]
    fn new_tree_brings_the_welcome_card_back_after_a_dismiss() {
        let mut app = LineageApp::new(None);
        let ctx = egui::Context::default();
        run_frame(&mut app, &ctx, vec![]);
        let at = welcome_rect(&app, WelcomeAction::Dismiss).center();
        click_at(&mut app, &ctx, at);
        assert!(app.welcome_dismissed);
        app.new_document();
        assert!(!app.welcome_dismissed, "a new tree clears the dismissal");
        run_frame(&mut app, &ctx, vec![]);
        welcome_rect(&app, WelcomeAction::AddFirstPerson);
    }

    #[test]
    fn long_home_names_keep_their_star_at_the_minimum_window() {
        let mut d = TreeDocument::new();
        let long = d.add_person(PersonData::named("W".repeat(60))).unwrap();
        d.set_home_person(Some(long)).unwrap();
        let mut app = LineageApp::new(None);
        app.replace_document(d, None);
        let ctx = egui::Context::default();
        narrow_frame(&mut app, &ctx, vec![]);
        narrow_frame(&mut app, &ctx, vec![]);
        assert_eq!(app.canvas_layout.home_stars, vec![long]);
    }
}
