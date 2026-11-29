# Lineage

A simple, fast, local-first cross-platform genealogy application for Windows, Linux, and macOS, built in Rust with `eframe`/`egui` (`DEC-0008`).

## Workspace

| Crate | Purpose |
|---|---|
| `crates/lineage-core` | Headless domain model (`TreeDocument`), deterministic generational `TreeLayoutEngine`, atomic `.lineage` JSON save/load, GEDCOM 5.5.1 / 7.0 import and export, whole-tree SVG / PNG / PDF image export (pure Rust: `resvg`, `svg2pdf`), optional modules, the offline declarative data-pack manager (`packs`: manifest validation, SHA-256 integrity, local store) and offline gazetteer packs (`gazetteer_packs`: typed place data with aliases and coordinates, indexed place autocomplete). No GUI dependencies. |
| `crates/lineage-app` | `eframe`/`egui` desktop binary `lineage`: pan/zoom tree canvas, Fit All, search-and-center, native Open/Save/Save As, inspector. |

```sh
cargo test                       # all unit tests
cargo build --release            # produces target/release/lineage
cargo run --release -p lineage-app -- path/to/tree.lineage
```

`Cargo.lock` is committed; CI and release builds use `--locked`.

Large trees: `lineage_core::synthetic` generates deterministic multi-generational test trees of
any size, and `cargo test --release -p lineage-core --test large_tree_baseline -- --ignored
--nocapture` times layout, search, validation, duplicate scanning and save/load at 1,000, 5,000
and 10,000 people. Measured numbers and targets are in
[docs/architecture/performance-baseline.md](docs/architecture/performance-baseline.md). Before a
release, run the manual
[cross-platform smoke checklist](docs/qa/cross-platform-smoke-checklist.md) on Windows, Linux
and macOS.

## CI and releases

CI runs on Forgejo Actions (`.forgejo/workflows/`). `ci.yml` runs `cargo test --locked --workspace` and `cargo clippy --locked --workspace --all-targets -- -D warnings` on the `ubuntu-latest` and `macos-arm64` runners for pushes to `develop`/`main` and for pull requests. Forgejo has no Windows runner, so Windows is covered by the release cross-build only.

`release.yml` runs on `v*` tags (e.g. `git tag v0.1.0 && git push origin v0.1.0`) and on manual `workflow_dispatch`. It builds four archives and uploads each as a workflow artifact:

| Archive | Runner | Target |
|---|---|---|
| `lineage-<version>-linux-x64.tar.gz` | `ubuntu-latest` | `x86_64-unknown-linux-gnu` |
| `lineage-<version>-windows-x64.zip` (`lineage.exe`) | `ubuntu-latest` | `x86_64-pc-windows-gnu` (mingw-w64 cross-build) |
| `lineage-<version>-macos-arm64.tar.gz` | `macos-arm64` | `aarch64-apple-darwin` |
| `lineage-<version>-macos-x64.tar.gz` | `macos-arm64` | `x86_64-apple-darwin` |

`<version>` is the tag name (or the commit SHA for manual runs), with any character outside `A-Za-z0-9._-` replaced by `-`. On `v*` tags a Forgejo Release is created or updated with all four archives plus `SHA256SUMS.txt`. Tags containing `-` (e.g. `v0.2.0-rc.1`) are marked as pre-releases. To run a binary:

```sh
tar -xzf lineage-<version>-linux-x64.tar.gz && ./lineage           # Linux (x86_64)
tar -xzf lineage-<version>-macos-arm64.tar.gz && open Lineage.app  # macOS Apple Silicon
tar -xzf lineage-<version>-macos-x64.tar.gz && open Lineage.app    # macOS Intel
xattr -dr com.apple.quarantine Lineage.app                          # macOS, if Gatekeeper blocks the unsigned app
```

macOS archives contain a `Lineage.app` bundle (`packaging/macos/Info.plist`, bundle id
`com.prtaltechnologies.lineage`, icon `packaging/icons/lineage.icns`; no document types are declared
until Finder open-document events are handled, so open files from inside the app). Linux archives add `lineage.desktop` and `lineage.png`; copy them to
`~/.local/share/applications/` and `~/.local/share/icons/hicolor/512x512/apps/` with
`lineage` on your `PATH`. Icons are generated from `packaging/icons/lineage.svg` by
`packaging/icons/build-icons.sh`.

On Windows, extract `lineage-<version>-windows-x64.zip` and run `lineage.exe` (SmartScreen may warn because the binary is unsigned).

Theme: the toolbar's Light/Dark Theme button, View → Toggle Light/Dark Theme or
Shift+Ctrl/Cmd+L switches the window and canvas palette; Light is the default and the choice
is remembered. On macOS a native menu bar (Lineage, File, Edit, View, Window) offers About,
Quit (Cmd+Q, asks about unsaved changes), New/Open/Save/Save As, Import/Export GEDCOM,
Export PNG/SVG/PDF, Export Private Copy…, Undo/Redo (text undo while a text field is focused), Fit All (Cmd+0),
Zoom In/Out (Cmd+= / Cmd+-) and the theme toggle.

Canvas: drag to pan, Ctrl/Cmd+scroll or pinch to zoom, click to select.
Shortcuts: Ctrl/Cmd+N new, +O open, +S save, Shift+Ctrl/Cmd+S save as, +0 fit all,
+Z undo, Shift+Ctrl/Cmd+Z or Ctrl/Cmd+Y redo (when no text field is focused; up to
100 steps, and typing in one inspector field counts as a single step). Ctrl/Cmd+F focuses
search. With the canvas focused (click it): Tab/Shift+Tab and the arrow keys move the
selection, `+`/`=` and `-` zoom, `0` fits all, Delete/Backspace asks to delete the selection.
Adding a child to someone with partners or co-parents, or adding a second parent, asks which
co-parent to use (or none) and whether to also link the parents as partners.
The inspector also edits birth and death places and, under each partner, the marriage date
and place (each an undoable step; cards on the canvas still show only name and dates).
A **Sex / Gender** dropdown right after the name records Unspecified (the default),
Female, Male, Other / Non-binary or Unknown as one undoable step; it is used by GEDCOM and
duplicate detection but not shown on cards, and an unspecified sex is not written to the file
(older files load and save unchanged).
**Merge People** (v0.4.7-alpha): each pair in **Find Duplicates…** has a **Merge…** button
that opens a side-by-side dialog of Person A (kept, keeps their id) and Person B (absorbed):
pick A or B for the name (with its name-part override), sex / gender, birth and death dates
and places, and house / title / ruler (shown when either person has them or the Dynasty
module is on, and preserved either way); notes can be kept from A, from B, or combined without
repeating identical text. **Swap** exchanges who is kept. A preview lists the parents, children
and partners after the merge (those moved from B are marked), how many shared links are
combined, how marriage details with a shared partner are reconciled (A's non-empty date and
place win, B fills the gaps), and any conflict that blocks the merge — merging a person with
their own ancestor or descendant or with their partner, a third parent, or partners who would
become ancestor and descendant. A blocked merge cannot be committed; a merge is one undo step,
moves selection, focus and collapsed branches to the kept person, and carries over unknown
file fields of the person and of their links (`lineage_core::merge`).
**Validate Tree…** (v0.4.8-alpha; Data ribbon → Quality, and the Edit menu) opens a
non-modal diagnostics window that checks the whole tree and refreshes live as you edit, undo
or redo. **Errors** are structural problems — ancestry cycles, self-referential links,
duplicate parent-child or partner links, dangling person references, marriage details without
a partnership, more than two parents, partners who are each other's ancestor (the editor
prevents these, so they appear mainly in imported or damaged data; `validate_parts` checks raw
graph parts before a document is built). **Warnings** are historical implausibilities: death
before birth, lifespans over 120 years, dates in the future, inverted ranges
(`Bet 1890 and 1880`), a parent born after their child, younger than 12 or older than 85 at
the birth (a mother older than 55), a child born more than a year after a parent's death, and
marriages dated before a partner's birth or after their death. **Notes** (informational)
list unreadable dates, dates before the year 1000, and isolated people or branches not
connected to the main tree. Dates are read conservatively — partial dates span every day they
allow, `Abt`/`Cal`/`Est` dates are widened by five years, `Bef`/`Aft` are open ended and free
text is never compared — so only certain implausibilities are flagged. Counts double as
severity filters, findings are grouped by severity, and each person link selects that person
and centres the canvas on them, expanding collapsed branches or clearing a focus or house
filter that hides them. Validation is strictly read-only: it never rewrites a date, link or any
other data (`lineage_core::validation`).
**Export Private Copy…** (v0.4.10-alpha; File menu, and Data ribbon → Export → Private Copy…)
writes a copy of the tree for sharing with living people hidden. The dialog offers GEDCOM 5.5.1,
GEDCOM 7.0, SVG, PNG and PDF, and three modes: **Redact living** (default: a living person stays
in the tree as “Living” with their name, dates, places, notes, sex, house, title and ruler flag
cleared; their family links are kept, with marriage details on those links cleared), **Exclude
living** (living people and every link to them are left out), and **Anonymize everyone** (each
person is “Person #N” with every fact and the ruler flag cleared; the family shape is kept). Living status is
estimated from the dates alone and read conservatively: a non-empty death date means deceased; a
birth date at least 110 years before today means deceased; a birth date that is readable and more
recent means living; no readable birth date means presumed living. Each person has a tick box to
override the estimate, and the dialog shows live counts of what the copy will contain. The copy is
built in memory and only it is written: the open tree, its `.lineage` file and its saved state are
never changed, and the open file cannot be chosen as the target. Notes and other text of deceased
people are copied as they are, so check the copy before sharing it
(`lineage_core::privacy`, `lineage_core::export_private`).
**Home Person** (v0.4.11-alpha; Inspector → *Set as Home Person*, ★ on the card, Home ribbon →
Navigate → *Go to Home*, or View → *Go to Home Person*) names one person per tree as the anchor
that relationships are measured from. The Inspector shows “Relationship to <Home>: …” under the
selected person, *Go to Home* selects and centres them (widening any focus that hides them), and
the Relationship Finder opens with Person A set to the Home Person. The anchor is written to the
`.lineage` file only when it is set, so a tree without one is saved byte-for-byte as before. It is
cleared when that person is deleted or left out of a private copy, and it moves to the kept
person when the Home Person is merged away. Undo and redo cover it
(`lineage_core::TreeDocument::set_home_person`).
**Timeline / Lifespan view** (v0.5.0-alpha; Explore → *Timeline…*, or View → *Timeline…*) draws
lifespans and marriages on one year axis for the selected family, the selected person's ancestors
or descendants, or the whole tree. Each row is a person: a solid bar for the years they certainly
lived, hatched caps where a birth or death is approximate (*Abt*, *Est*, *Cal*), before or after
(*Bef*, *Aft*) or in a range (*Bet … And …*, *From … To …*), a diamond for birth and death, and a dot
for each marriage. Hover a row for each date's exact original text and what it means. People whose
birth and death are both blank or not understood are listed in an *Unknown / undated* lane instead of
being placed. Click a name or bar to select that person and centre the tree on them; the arrow keys
and Tab move through the list and Enter selects. The timeline only reads dates: it shows each stored
text as it is, and never presents an approximate, partial or ranged date as an exact day
(`lineage_core::analyze_date`, `lineage_core::TimelineData`).
**Explore Sample Tree** (File menu, or the welcome card on an empty canvas) opens a fictional
four-generation family of sixteen people as an unsaved buffer titled *Sample Tree (unsaved)*. It
has no file behind it, so Save asks where to write and never overwrites a file of yours
(`lineage_core::sample_tree`).
A collapsible **Name parts** section breaks the name into prefix, given, surname prefix,
surname and suffix (GEDCOM `NPFX`/`GIVN`/`SPFX`/`SURN`/`NSFX`), parsed automatically from the
name — natural order or comma-inverted (`van der Berg, Dr. Jan, Jr.`). Editing a part stores the
parts as an override and rebuilds the name; the name stays the primary display name, and
**Reset to automatic** drops the override (files without overrides are unchanged).
While typing a place, a popup suggests places already used in the tree first (best match —
start of the place, then start of a word, then anywhere — then most frequent, with spelling
variants merged), followed by matches from a built-in offline gazetteer of about 3,800 places written in full
genealogical jurisdictions (`Chicago, Cook County, Illinois, United States`, `London, Greater
London, England, United Kingdom`, `Toronto, Ontario, Canada`): every US state, DC and Puerto
Rico with major counties and cities, the UK and Ireland by county, Canadian provinces, and
countries, regions and cities worldwide. Parts can be typed separately and US / Canadian postal
codes are understood (`springfield, il`). Up/Down select, Enter/Tab or a click accepts, Escape
hides it. Leaving a place field tidies its spacing and capitalises all-lower-case parts
(`chicago ,il` → `Chicago, IL`) as part of the same undo step.

Date fields (born, died, married) suggest the standard form of what you type (`feb 15 1944` →
`15 Feb 1944`), **both** readings of an ambiguous numeric date (`2/3/1944` → `3 Feb 1944`
month/day (US) or `2 Mar 1944` day/month), and the qualifier templates `Abt`, `Bef`, `Aft` and
`Bet … and …`. Leaving a date field rewrites an unambiguous date in standard form, in the same
undo step: `1944-02-15`, `February 15, 1944` and `2/15/1944` → `15 Feb 1944`; `c. 1920`,
`circa 1920`, `~1920` → `Abt 1920`; `before 1890` → `Bef 1890`; `after 1910` → `Aft 1910`;
`between 1880 and 1890` → `Bet 1880 and 1890`. Ambiguous (`2/3/1944`, two-digit years),
invalid, free-form (`spring 1920`) and non-Gregorian (`@#DJULIAN@ …`, `1750/51`) dates are left
exactly as typed. On GEDCOM export these standard dates are written in GEDCOM's upper case
(`ABT 1920`). Turn place and date formatting off with Settings → Auto-format places and dates in
the toolbar or View → Auto-format Places and Dates on macOS.

GEDCOM: **Import GEDCOM…** replaces the tree with a GEDCOM 5.5.1 or 7.0 file (names
with their `NPFX`/`GIVN`/`SPFX`/`SURN`/`NSFX` pieces, which are exported again for people with
name-part overrides, `SEX` (`M`/`F`/`X`/`U`, any case; a repeated or unrecognised
`SEX` is reported), birth/death dates and places (`BIRT`/`DEAT` `DATE`/`PLAC`), notes including shared
`NOTE`/`SNOTE` records, `FAM` partners with their `MARR` date and place, and children). The result is an unsaved tree with a fresh undo history, and any skipped tags or
relationships are listed in a scrollable, copyable warnings panel (reopen it from the status
bar). Save As refuses to overwrite the imported `.ged` file with a `.lineage` file. Files with ancestry cycles or partners who
are ancestor and descendant are rejected; a child listed in families with more than two
parents keeps the first two. **Export GEDCOM…** writes a UTF-8 GEDCOM 5.5.1 copy (`.ged`)
without changing the current file or its saved state (it refuses to overwrite the open
`.lineage` file). Children of the same two parents share one `FAM`; a child with only one known
parent gets a `FAM` of their own (so half-siblings are not shown as full siblings); two co-parents
who are not partners are marked with the `_NOPARTNER` extension tag so re-importing does not make
them partners. Names, dates or places GEDCOM cannot hold verbatim (a literal `/`, line breaks,
odd whitespace) are written in normalised form plus `_FULLNAME`/`_FULLDATE`/`_FULLPLACE`
extensions so Lineage
reads them back exactly; the export lists them, as other programs see only the normalised form.
Titles / epithets are written as the standard `TITL` (with a `_FULLTITLE` extension when the
text needs it), and houses and rulers as the Lineage `_HOUSE` / `_RULER Y` extension tags.
Sex is written as `SEX F` / `M` / `U` (none when unspecified); Other / Non-binary is `SEX X` in
GEDCOM 7.0, and in 5.5.1 — which only defines `M`/`F`/`U` — the standard `SEX U` plus a
`_SEX X` extension that Lineage reads back exactly (listed in the export report).

Optional modules: **View → Modules…** (also on the ribbon's View tab) lists Lineage's optional
feature modules with their version, description and dependencies, and switches each on or off.
The choice is an app preference, never stored in a tree; turning a module off only hides its
tools and visuals, and everything it shows stays in your files. The **Dynasty** module below is
off by default. See [docs/architecture/modular-engine.md](docs/architecture/modular-engine.md).

Data packs: **View → Data Packs…** (also on the ribbon's View tab) manages declarative data
packs — gazetteers, historical places, custom calendars, themes, heraldry assets, name
dictionaries, localization and historical reference datasets. A pack is a local folder with a
`manifest.json` (id, name, SemVer version, category, author, license, attribution, minimum
Lineage version, dependencies, conflicts, and every data file with its SHA-256 and size).
**Install from Folder…** verifies the manifest, compatibility, paths, file types and contents,
size limits and checksums, then copies the pack into the data packs folder (shown in the dialog
and changeable; by default `packs` in Lineage's app data folder); installing a newer version
updates it in place and a failed update keeps the old one. Each pack shows its category,
version, license / attribution and integrity / compatibility status, and can be enabled
(together with its dependencies; conflicting packs are refused) or removed. Packs never contain
programs or scripts (SVG is refused for now because it can embed scripts), and Lineage never downloads them. Enabled packs and the folder are app
preferences. See [docs/architecture/data-packs.md](docs/architecture/data-packs.md).

Gazetteer packs: an enabled data pack of category `gazetteer` adds its places to place
autocomplete straight away (and drops them again when disabled, updated or removed), after the
tree's own places and next to the built-in gazetteer. Each place carries its administrative
levels (town / county / state or province / country), so places of the same name are told apart
(`Springfield, Windsor County, Vermont, United States`), and may list historical names and other
spellings: typing `Constantinople`, `Leningrad` or `Dade County` suggests `Istanbul, Turkey`,
`Saint Petersburg, Russia` or `Miami-Dade County, Florida, United States`, with the matched name,
kind of place and pack shown next to the suggestion. Optional coordinates, the pack's
attribution and dataset versions are kept, and the Data Packs dialog shows how many places each
pack adds. Packs are read only when a place is first looked up; one whose data is damaged or in
an unknown format is left out with a clear message, and suggestions fall back to the built-in
gazetteer. Everything stays offline. See
[docs/architecture/gazetteer-packs.md](docs/architecture/gazetteer-packs.md).

Ready-made US packs (v0.4.5-alpha): the repository's `packs/` folder holds two complete
gazetteer packs built from the public-domain US Census Bureau 2024 Gazetteer Files.
`packs/us-counties` has all 3,222 counties and county equivalents (parishes, boroughs, census
areas, independent cities, Puerto Rico municipios, Connecticut planning regions, DC), and
`packs/us-populated-places` has all 32,333 incorporated places and census-designated places, all
with coordinates. To use them, open **View → Data Packs… → Install from Folder…**, choose
`packs/us-counties` or `packs/us-populated-places`, then enable the pack. After that,
`Autauga County, Alabama, United States`, `Orleans Parish, Louisiana, United States` or
`Abbeville, South Carolina, United States` show up as you type. The packs are not compiled into
the app, so they do not add to its size. `scripts/build_us_gazetteer_packs.py` regenerates them
from the Census files reproducibly (`--check` verifies the committed copies).

Houses, titles and succession (the opt-in **Dynasty** module): the Inspector's **Dynasty &
Title** section holds a **House**
(completing the houses already in the tree), a **Title / Epithet**, and a **Ruler / Succession**
box. Cards of people with a house get a colour-coded accent bar (the same house always gets the
same colour), rulers get a crown badge, and title and house appear on a line under the name, in
the canvas and in image exports alike. On the **Explore** tab, **Succession** highlights rulers
and the line of descent linking each ruler to the next, and **House Filter** shows only one house
and the partners of its members. Both are view settings: they never change the tree, its undo
history or the saved file. The new fields are left out of `.lineage` files when unused, so older
files load unchanged and are saved byte-identically apart from the schema version.

### Local person portraits

Select a person and choose **Attach Portrait…** in the Inspector to copy in a PNG or JPEG.
Lineage keeps a local PNG no larger than 256 × 256 pixels, preserves the aspect ratio, and
strips source metadata. The original is not changed or needed after attachment. To replace a
portrait, attach another image; if the asset is missing or unreadable, the Inspector offers
**Re-link Portrait…** and **Clear Portrait**. Attach, replace and clear can be undone. **View →
Show Portraits on Cards** (also in ribbon Settings) shows thumbnails or gender-coded placeholders
when no image is available. Turning it off removes the slot without changing the tree or the
Inspector preview. The Inspector shows a placeholder for an unattached portrait and a warning
for a missing or unreadable attachment.

Portrait files sit in a sidecar folder alongside the tree: `Family.lineage` uses
`Family.portraits/`, and the JSON stores only relative references. Until Save or Save As,
new attachments are staged in memory. **Save As** copies the readable portraits currently
referenced by the tree into the new tree’s sidecar; the old tree is left alone. Missing or
corrupt images do not stop a tree from opening. To move or back up a tree, keep the `.lineage`
file, its matching `.portraits/` folder, and any `.lineage.bak` together, with their names
unchanged. The `.bak` is a JSON backup, not a separate copy of the images. Lineage does not
automatically delete old portrait files: an undo step or backup can still refer to them. In an
open session, undo after Save As can still use historical assets at their original location.

**Sharing and privacy:** A sidecar may contain photos of living people and old portraits no
longer shown in the current tree. Do not share it as a private copy. Redacting living people
clears their portrait references; excluding them removes their records; anonymizing everyone
clears all references. GEDCOM 5.5.1 and 7.0 do not import or export these attachments, and
SVG/PNG/PDF tree exports do not include portraits. Neither regular nor private exports copy
sidecar files.

File format versions: `.lineage` files carry a schema version (currently 2) that is separate from
the release version. Files from older Lineage releases (version 1) open normally. Saving upgrades
them, and the original is first kept as `<name>.lineage.v1.bak` next to the usual
`<name>.lineage.bak`. Files from a newer Lineage are refused with a request to update, and are
never overwritten or replaced by an older backup. Fields this build does not understand are kept
when the file is saved. See [docs/architecture/schema-versioning.md](docs/architecture/schema-versioning.md).

Image export: the **Export Image / PDF** menu offers **Export PNG…**, **Export SVG…** and
**Export PDF…**, each saving the whole tree (every person card with name and birth–death dates,
partner lines and parent→children connectors). A file name typed without an extension gets the
chosen format's extension; an explicit `.png`/`.svg`/`.pdf` extension decides the format. Like
Export GEDCOM it is a copy: the current file and its saved state are unchanged, and it refuses to
overwrite the open `.lineage` file or the imported `.ged` file. PNGs render at 2× for crisp text,
scaled down to at most 16384 px per side and 40 megapixels for very large trees; PDFs are a single
vector page sized to the tree plus a 0.5-inch margin (scaled down to the 200-inch PDF page limit
if needed). PNG and PDF text uses an embedded font (Ubuntu Light: Latin, Greek, Cyrillic), so such
names look identical on every machine; other scripts (CJK, Hangul, Arabic, …) fall back to the
fonts installed on the system, and the status bar lists any character no font can draw. SVG text
uses the viewer's fonts. Files are written atomically.
