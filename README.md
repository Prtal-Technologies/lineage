# Lineage

A simple, fast, local-first cross-platform genealogy application for Windows, Linux, and macOS, built in Rust with `eframe`/`egui` (`DEC-0008`).

## Workspace

| Crate | Purpose |
|---|---|
| `crates/lineage-core` | Headless domain model (`TreeDocument`), deterministic generational `TreeLayoutEngine`, atomic `.lineage` JSON save/load, GEDCOM 5.5.1 / 7.0 import and export, whole-tree SVG / PNG / PDF image export (pure Rust: `resvg`, `svg2pdf`). No GUI dependencies. |
| `crates/lineage-app` | `eframe`/`egui` desktop binary `lineage`: pan/zoom tree canvas, Fit All, search-and-center, native Open/Save/Save As, inspector. |

```sh
cargo test                       # all unit tests
cargo build --release            # produces target/release/lineage
cargo run --release -p lineage-app -- path/to/tree.lineage
```

`Cargo.lock` is committed; CI and release builds use `--locked`.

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
Export PNG/SVG/PDF, Undo/Redo (text undo while a text field is focused), Fit All (Cmd+0),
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
While typing a place, a popup suggests places already used in the tree first (best match —
start of the place, then start of a word, then anywhere — then most frequent, with spelling
variants merged), followed by matches from a small built-in offline gazetteer; Up/Down select, Enter/Tab or a click
accepts, Escape hides it. Leaving a place field tidies its spacing and capitalises
all-lower-case parts (`chicago ,il` → `Chicago, IL`) as part of the same undo step; turn this
off with Settings → Auto-format places in the toolbar or View → Auto-format Places on macOS.

GEDCOM: **Import GEDCOM…** replaces the tree with a GEDCOM 5.5.1 or 7.0 file (names,
birth/death dates and places (`BIRT`/`DEAT` `DATE`/`PLAC`), notes including shared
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
