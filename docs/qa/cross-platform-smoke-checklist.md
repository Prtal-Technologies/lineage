# Cross-platform native GUI smoke checklist

Manual release smoke test for the Lineage desktop app on **Windows**, **Linux** and **macOS**
(ROADMAP 7.1, TASK-0129). CI runs the automated tests on Linux and macOS only and cross-builds
Windows without running it (see the README), so no native window is opened on any platform
in CI. Run this checklist on real hardware (or a full desktop VM) for every pre-release tag
and record the results in the run log at the bottom.

## Matrix

| Platform | Archive | Minimum to cover |
|---|---|---|
| Windows 10/11 x64 | `lineage-<version>-windows-x64.zip` | one machine at 100% and one at 150% or 200% display scaling |
| Linux x64 | `lineage-<version>-linux-x64.tar.gz` | one Wayland and one X11 session (e.g. GNOME on Wayland, Xfce or GNOME on Xorg) |
| macOS Apple Silicon | `lineage-<version>-macos-arm64.tar.gz` | Retina display |
| macOS Intel | `lineage-<version>-macos-x64.tar.gz` | Intel Mac, or skip and note it |

Check the archive against `SHA256SUMS.txt` before testing. Use a fresh user profile where you
can, so preferences and installed packs from earlier releases do not hide first-run problems.

## Test data

* `large.lineage`: a 5,000-person tree generated with `lineage_core::synthetic::generate(5_000,
  0x11aea6e)` (for example from a scratch test that calls `lineage_core::file::save`).
* A GEDCOM 5.5.1 file and a GEDCOM 7.0 file with non-ASCII names (e.g. `Zoë Ångström`,
  `Дмитрий`), marriages and places.
* `packs/us-counties` from the repository.

## Steps

Tick each box per platform. "Expected" says what counts as a pass.

### 1. Launch and cold start
- [ ] Extract and start the app (Windows: `lineage.exe`, SmartScreen may warn about an unsigned
  binary; Linux: `./lineage`; macOS: `open Lineage.app`, after
  `xattr -dr com.apple.quarantine Lineage.app` if Gatekeeper blocks it).
  Expected: the window appears with an empty-tree canvas and "Add first person" button.
- [ ] Cold-start feel: quit, then launch again and time it roughly by stopwatch until the
  window can be used. Expected: under about 2 s on a recent machine; note the time.
- [ ] Window icon and title are right (macOS Dock icon, Windows taskbar, Linux
  `lineage.desktop` entry once installed).
- [ ] The release version is right: macOS → Lineage → About Lineage; on Windows/Linux, where
  the native menu bar is absent, check the `2 VERS` line under `1 SOUR LINEAGE` in an exported
  GEDCOM.

### 2. Create, edit, undo
- [ ] Add a first person, then a partner, a child and a parent. Expected: cards and connectors
  appear and the new person is selected.
- [ ] Edit name, sex, birth/death dates and places in the inspector; type a place and accept an
  autocomplete suggestion.
- [ ] Undo and redo (Ctrl+Z / Ctrl+Shift+Z or Ctrl+Y; Cmd on macOS) through the edits.
  Expected: each step restores exactly; typing in one field undoes as a single step.
- [ ] Delete a person (Delete/Backspace on the canvas asks first), then undo.

### 3. Save and reopen
- [ ] Save As `smoke.lineage` in a folder with spaces and non-ASCII characters
  (e.g. `Family Trees/Généalogie`). Quit, relaunch and open it. Expected: identical tree.
- [ ] Open `large.lineage`. Expected: opens in about a second or less, Fit All frames it, pan
  and zoom stay smooth when zoomed in, search finds people as you type.
- [ ] Quitting with unsaved changes asks to save.

### 4. Crash recovery from `.bak`
- [ ] Save `smoke.lineage` twice so `smoke.lineage.bak` exists next to it.
- [ ] Damage the main file (e.g. truncate it to half its size in a text editor) and open it.
  Expected: "Recover from backup?" is offered; accepting loads the backup with the status
  "Recovered smoke.lineage from backup smoke.lineage.bak …", the tree is marked modified, and the
  damaged file is untouched until you save.
- [ ] Kill the app mid-session (Task Manager / `kill -9` / Force Quit) after saving, relaunch,
  reopen. Expected: the last saved state, no corrupt or zero-byte file.

### 5. GEDCOM 5.5.1 / 7.0
- [ ] Import the 5.5.1 file and the 7.0 file. Expected: people, links, dates, places and
  non-ASCII names come through; any import warnings are listed, not silently dropped.
- [ ] Export GEDCOM as 5.5.1 and as 7.0 and re-import each. Expected: the same people and links;
  the open `.lineage` file is unchanged and export refuses to overwrite it.

### 6. Image export: SVG, PNG, PDF
- [ ] Export SVG, PNG and PDF of a small tree and of `large.lineage`, opening each in the
  platform's default viewer (browser, Photos/Preview, PDF reader).
  Expected: every card, partner line and connector is present; PNG/PDF text uses the embedded
  font and non-Latin names that need system fonts render or are listed in the status bar.
- [ ] Typing a name without extension adds the chosen one.

### 7. Data packs and autocomplete
- [ ] View → Data Packs… → Install from Folder… → `packs/us-counties`, then enable it.
  Expected: integrity and compatibility show OK, the place count is shown.
- [ ] In a place field type `Orleans Par`. Expected: `Orleans Parish, Louisiana, United States`
  is suggested with the pack's name; Up/Down, Enter/Tab and Escape work.
- [ ] Disable the pack. Expected: its places stop being suggested straight away.
- [ ] Restart. Expected: pack, enabled state and pack folder are remembered.

### 8. Validate Tree diagnostics
- [ ] Data ribbon → Quality → Validate Tree… (also in the Edit menu) on `large.lineage`.
  Expected: opens without a noticeable pause, no errors.
- [ ] Enter a death date before a birth date. Expected: a warning appears live; clicking the
  person link selects them; fixing or undoing removes it.
- [ ] Severity counts filter the list.

### 9. High-DPI scaling
- [ ] At 100% and at 150–200% scaling (Windows display settings, GNOME/KDE fractional scaling,
  macOS Retina vs a non-Retina external screen): text is crisp, not blurry; ribbon icons,
  cards and dialogs are sized consistently; nothing is cut off.
- [ ] Drag the window between monitors with different scale factors. Expected: it re-scales
  without layout glitches.
- [ ] Zoom the canvas (Ctrl/Cmd+scroll or pinch). Expected: card text stays legible down to the
  zoom where text is hidden, and the minimap viewport box follows.

### 10. Keyboard navigation
- [ ] Ctrl/Cmd+F focuses search; Ctrl/Cmd+N/O/S/Shift+S, +0 (Fit All) and +=/− work.
- [ ] Click the canvas, then Tab/Shift+Tab and the arrow keys move the selection; `+`/`=`, `-`
  and `0` zoom and fit; Delete/Backspace asks to delete.
- [ ] Tab moves through inspector fields and dialog buttons in a sensible order; Escape closes
  dialogs; focus is always visible.
- [ ] macOS: the native menu bar items and Cmd+Q (asks about unsaved changes) work.
- [ ] Light/Dark theme toggle (Shift+Ctrl/Cmd+L) switches canvas and window and is remembered.

## Run log

Copy one row per platform per release.

| Version | Platform / OS version | Display / scale | Tester | Date | Result | Notes / issues |
|---|---|---|---|---|---|---|
| | | | | | | |
