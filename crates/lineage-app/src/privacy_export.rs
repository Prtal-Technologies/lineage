//! State of the Export Private Copy… dialog (TASK-0130, ROADMAP 7.2).
//!
//! The dialog itself is drawn by `app.rs`, like the other dialogs. This
//! module holds what it decides: the living-people mode, the export format,
//! the manual living / deceased overrides, and a cached preview of the
//! private copy's counts and per-person rows. It is plain data, so the rules
//! are tested without a window.

use std::path::{Path, PathBuf};

use lineage_core::{
    export_private, living_entries, preview_privacy, ExportError, ExportFormat, ExportOptions,
    GedcomVersion, LivingEntry, LivingOverride, LivingOverrides, PersonId, PrivacyMode,
    PrivacyOptions, PrivacyReport, PrivateExport, PrivateFormat, TreeDocument, GEDCOM_EXTENSION,
};

/// A format the private copy can be written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportChoice {
    Gedcom551,
    Gedcom70,
    Svg,
    Png,
    Pdf,
}

impl ExportChoice {
    /// Every choice, in the order the dialog lists them.
    pub const ALL: [ExportChoice; 5] = [
        ExportChoice::Gedcom551,
        ExportChoice::Gedcom70,
        ExportChoice::Svg,
        ExportChoice::Png,
        ExportChoice::Pdf,
    ];

    /// Label shown in the dialog and in the file dialog's filter.
    pub fn label(self) -> &'static str {
        match self {
            ExportChoice::Gedcom551 => "GEDCOM 5.5.1",
            ExportChoice::Gedcom70 => "GEDCOM 7.0",
            ExportChoice::Svg => "SVG image",
            ExportChoice::Png => "PNG image",
            ExportChoice::Pdf => "PDF document",
        }
    }

    /// File extension without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            ExportChoice::Gedcom551 | ExportChoice::Gedcom70 => GEDCOM_EXTENSION,
            ExportChoice::Svg => ExportFormat::Svg.extension(),
            ExportChoice::Png => ExportFormat::Png.extension(),
            ExportChoice::Pdf => ExportFormat::Pdf.extension(),
        }
    }

    /// The core format this choice writes.
    pub fn format(self) -> PrivateFormat {
        match self {
            ExportChoice::Gedcom551 => PrivateFormat::Gedcom(GedcomVersion::V551),
            ExportChoice::Gedcom70 => PrivateFormat::Gedcom(GedcomVersion::V70),
            ExportChoice::Svg => PrivateFormat::Image(ExportFormat::Svg),
            ExportChoice::Png => PrivateFormat::Image(ExportFormat::Png),
            ExportChoice::Pdf => PrivateFormat::Image(ExportFormat::Pdf),
        }
    }
}

/// Modes the dialog offers (the default `None` is a plain copy, not offered).
pub const OFFERED_MODES: [PrivacyMode; 3] = [
    PrivacyMode::RedactLiving,
    PrivacyMode::ExcludeLiving,
    PrivacyMode::AnonymizeAll,
];

/// Plain-language line for each offered mode, shown under its radio button.
pub fn mode_hint(mode: PrivacyMode) -> &'static str {
    match mode {
        PrivacyMode::None => "Every person and fact is copied.",
        PrivacyMode::RedactLiving => {
            "Living people stay in the tree as “Living”. Their name, dates, places, notes, sex, \
             house, title and ruler flag are cleared, and the marriage details on their \
             partnerships are cleared. The family links themselves are kept."
        }
        PrivacyMode::ExcludeLiving => {
            "Living people and every relationship with them are left out of the copy."
        }
        PrivacyMode::AnonymizeAll => {
            "Everyone is named “Person #N” and loses dates, places, notes, sex, house, title, \
             ruler flag and marriage details. The family shape is kept."
        }
    }
}

/// What the dialog shows for one state of its options: computed once and
/// reused until a mode or an override changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewSnapshot {
    options: PrivacyOptions,
    pub report: PrivacyReport,
    /// Every person, in id order, with their classification.
    pub people: Vec<LivingEntry>,
}

/// The Export Private Copy… dialog's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyExportDialog {
    pub mode: PrivacyMode,
    pub choice: ExportChoice,
    /// Manual living / deceased decisions, keyed by person.
    pub overrides: LivingOverrides,
    /// Preview for the current options; refreshed by [`Self::refresh`].
    pub snapshot: Option<PreviewSnapshot>,
}

impl Default for PrivacyExportDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivacyExportDialog {
    /// Redacts living people and writes GEDCOM 5.5.1, the same default the
    /// plain GEDCOM export uses.
    pub fn new() -> Self {
        PrivacyExportDialog {
            mode: PrivacyMode::RedactLiving,
            choice: ExportChoice::Gedcom551,
            overrides: LivingOverrides::new(),
            snapshot: None,
        }
    }

    /// The core options for the current mode and overrides.
    pub fn options(&self) -> PrivacyOptions {
        let mut o = PrivacyOptions::new(self.mode);
        o.overrides = self.overrides.clone();
        o
    }

    /// Recomputes the snapshot when the options no longer match it. Call
    /// before reading [`Self::snapshot`].
    pub fn refresh(&mut self, doc: &TreeDocument) {
        let options = self.options();
        let stale = self.snapshot.as_ref().is_none_or(|s| s.options != options);
        if stale {
            self.snapshot = Some(PreviewSnapshot {
                report: preview_privacy(doc, &options),
                people: living_entries(doc, &options),
                options,
            });
        }
    }

    /// Sets whether `id` is hidden in the copy. `automatic_living` is the
    /// heuristic's answer for them; the override is stored only when it
    /// differs from that answer, so the map only records real decisions.
    pub fn set_hidden(&mut self, id: PersonId, automatic_living: bool, hide: bool) {
        if hide == automatic_living {
            self.overrides.remove(&id);
        } else {
            let decision = if hide {
                LivingOverride::Living
            } else {
                LivingOverride::Deceased
            };
            self.overrides.insert(id, decision);
        }
    }

    /// The file name the save dialog suggests. It is never taken from the
    /// open file, whose name may hold a living person's surname: a copy made
    /// under AnonymizeAll is `anonymized-tree`, any other is `private-tree`.
    pub fn default_file_name(&self) -> String {
        let stem = match self.mode {
            PrivacyMode::AnonymizeAll => "anonymized-tree",
            PrivacyMode::None | PrivacyMode::RedactLiving | PrivacyMode::ExcludeLiving => {
                "private-tree"
            }
        };
        format!("{stem}.{}", self.choice.extension())
    }

    /// Builds the private copy in the chosen format.
    pub fn export(
        &self,
        doc: &TreeDocument,
        card: lineage_core::CardFeatures,
    ) -> Result<PrivateExport, ExportError> {
        export_private(
            doc,
            &self.options(),
            self.choice.format(),
            ExportOptions { card },
        )
    }
}

/// `path` ending in the chosen format's extension. The format is chosen in
/// the dialog, so a name that does not already end in it gets it appended
/// (nothing the user typed is dropped).
pub fn with_choice_extension(path: &Path, choice: ExportChoice) -> PathBuf {
    let ext = choice.extension();
    let ends = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext));
    if ends {
        return path.to_path_buf();
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{ext}"));
    PathBuf::from(name)
}

/// The live summary of the whole tree: who is living and who is not.
pub fn tree_summary(r: &PrivacyReport) -> String {
    format!(
        "The tree has {} {}: {} living, {} presumed living (no readable birth date), {} deceased{}.",
        r.people,
        if r.people == 1 { "person" } else { "people" },
        r.living,
        r.presumed_unknown,
        r.deceased,
        if r.overridden == 0 {
            String::new()
        } else {
            format!(", {} set by you", r.overridden)
        }
    )
}

/// The live summary of the copy: what the chosen mode does to it.
pub fn copy_summary(r: &PrivacyReport) -> String {
    format!(
        "The copy has {} {} ({}), {} of {} {}, and {} marriage {} cleared.",
        r.people_in_output(),
        if r.people_in_output() == 1 {
            "person"
        } else {
            "people"
        },
        mode_effect(r),
        r.links_kept,
        r.links_total,
        if r.links_total == 1 { "link" } else { "links" },
        r.cleared_marriages,
        if r.cleared_marriages == 1 {
            "record"
        } else {
            "records"
        },
    )
}

/// What the mode did, in a few words (for the copy summary and the status line).
pub fn mode_effect(r: &PrivacyReport) -> String {
    match r.mode {
        PrivacyMode::None => "nothing hidden".to_owned(),
        PrivacyMode::RedactLiving => format!("{} living redacted", r.redacted_people),
        PrivacyMode::ExcludeLiving => format!("{} living left out", r.removed_people),
        PrivacyMode::AnonymizeAll => format!("all {} anonymized", r.anonymized_people),
    }
}

/// The disclosure shown at the top of the dialog.
pub const DISCLOSURE: &str = "Your open tree and its .lineage file are not changed. This writes a \
     separate copy with the living people handled as chosen below. People the dates cannot place \
     count as living. Notes and other text of deceased people are copied as they are, so check the \
     copy before you share it.";

#[cfg(test)]
mod tests {
    use super::*;
    use lineage_core::{PersonData, PersonId as Id};

    fn doc() -> TreeDocument {
        let mut d = TreeDocument::new();
        d.add_person(PersonData {
            birth: "1850".into(),
            death: "1900".into(),
            ..PersonData::named("Old")
        })
        .unwrap();
        d.add_person(PersonData {
            birth: "1990".into(),
            ..PersonData::named("Young")
        })
        .unwrap();
        d.add_person(PersonData::named("Unknown")).unwrap();
        d
    }

    #[test]
    fn choices_map_to_their_formats_and_extensions() {
        assert_eq!(ExportChoice::ALL.len(), 5);
        assert_eq!(ExportChoice::Gedcom551.extension(), GEDCOM_EXTENSION);
        assert_eq!(ExportChoice::Gedcom70.extension(), GEDCOM_EXTENSION);
        assert_eq!(ExportChoice::Pdf.extension(), "pdf");
        assert_eq!(
            ExportChoice::Png.format(),
            PrivateFormat::Image(ExportFormat::Png)
        );
        assert_eq!(
            ExportChoice::Gedcom70.format(),
            PrivateFormat::Gedcom(GedcomVersion::V70)
        );
    }

    #[test]
    fn the_dialog_offers_three_modes_and_redacts_by_default() {
        let d = PrivacyExportDialog::new();
        assert_eq!(d.mode, PrivacyMode::RedactLiving);
        assert_eq!(d.choice, ExportChoice::Gedcom551);
        assert!(!OFFERED_MODES.contains(&PrivacyMode::None));
        for mode in OFFERED_MODES {
            assert!(!mode_hint(mode).is_empty());
        }
    }

    #[test]
    fn the_snapshot_tracks_mode_and_overrides() {
        let doc = doc();
        let mut d = PrivacyExportDialog::new();
        d.refresh(&doc);
        let s = d.snapshot.clone().unwrap();
        assert_eq!(s.report.mode, PrivacyMode::RedactLiving);
        assert_eq!((s.report.living, s.report.presumed_unknown), (1, 1));
        assert_eq!(s.report.deceased, 1);

        // Unchanged options keep the same snapshot.
        d.refresh(&doc);
        assert_eq!(d.snapshot.as_ref().unwrap().report, s.report);

        // "Old" was deceased by date; hiding them too leaves nobody shown.
        d.set_hidden(Id(1), false, true);
        d.refresh(&doc);
        assert_eq!(d.snapshot.as_ref().unwrap().report.redacted_people, 3);
        d.mode = PrivacyMode::ExcludeLiving;
        d.refresh(&doc);
        assert_eq!(d.snapshot.as_ref().unwrap().report.removed_people, 3);
    }

    #[test]
    fn toggles_store_only_real_decisions() {
        let mut d = PrivacyExportDialog::new();
        // Young (automatically living) shown: an override.
        d.set_hidden(Id(2), true, false);
        assert_eq!(d.overrides.get(&Id(2)), Some(&LivingOverride::Deceased));
        // Back to the automatic answer: the override goes.
        d.set_hidden(Id(2), true, true);
        assert!(d.overrides.is_empty());
        // Old (automatically deceased) hidden: an override.
        d.set_hidden(Id(1), false, true);
        assert_eq!(d.overrides.get(&Id(1)), Some(&LivingOverride::Living));
    }

    #[test]
    fn suggested_names_never_come_from_the_open_file() {
        let mut d = PrivacyExportDialog::new();
        assert_eq!(d.default_file_name(), "private-tree.ged");
        d.choice = ExportChoice::Pdf;
        assert_eq!(d.default_file_name(), "private-tree.pdf");
        d.mode = PrivacyMode::AnonymizeAll;
        assert_eq!(d.default_file_name(), "anonymized-tree.pdf");
    }

    #[test]
    fn exporting_leaves_out_the_living() {
        let doc = doc();
        let d = PrivacyExportDialog {
            mode: PrivacyMode::ExcludeLiving,
            ..PrivacyExportDialog::new()
        };
        let out = d.export(&doc, lineage_core::CardFeatures::PLAIN).unwrap();
        let text = String::from_utf8(out.bytes).unwrap();
        assert!(text.contains("Old"));
        assert!(!text.contains("Young"));
        assert!(!text.contains("Unknown"));
        assert_eq!(out.report.removed_people, 2);
    }

    #[test]
    fn the_chosen_format_is_the_file_type() {
        let ged = ExportChoice::Gedcom551;
        assert_eq!(
            with_choice_extension(Path::new("/a/Smith"), ged),
            PathBuf::from("/a/Smith.ged")
        );
        assert_eq!(
            with_choice_extension(Path::new("/a/Smith.GED"), ged),
            PathBuf::from("/a/Smith.GED")
        );
        // A name with another extension keeps it and gains the right one.
        assert_eq!(
            with_choice_extension(Path::new("/a/Smith.txt"), ExportChoice::Pdf),
            PathBuf::from("/a/Smith.txt.pdf")
        );
    }

    #[test]
    fn summaries_describe_the_mode_and_the_overrides() {
        let doc = doc();
        let mut d = PrivacyExportDialog::new();
        d.refresh(&doc);
        let r = d.snapshot.clone().unwrap().report;
        assert_eq!(
            tree_summary(&r),
            "The tree has 3 people: 1 living, 1 presumed living (no readable birth date), 1 deceased."
        );
        assert_eq!(
            copy_summary(&r),
            "The copy has 3 people (2 living redacted), 0 of 0 links, and 0 marriage records cleared."
        );
        d.set_hidden(Id(1), false, true);
        d.refresh(&doc);
        let r = d.snapshot.unwrap().report;
        assert!(tree_summary(&r).ends_with("1 set by you."));
        assert!(copy_summary(&r).contains("(3 living redacted)"));
    }
}
