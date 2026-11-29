# Declarative data packs

Status: adopted in v0.4.3-alpha (TASK-0123, ROADMAP 7.3).
Code: `crates/lineage-core/src/packs.rs` (manifest, verification, store, manager),
`crates/lineage-app/src/app.rs` (preferences, Data Packs… dialog), `crates/lineage-app/src/main.rs`
(start-up). Tests: `crates/lineage-core/tests/data_packs.rs`, `packs::tests`, `app::tests::data_pack*`.

## Why

Reference data that not everyone needs — regional gazetteers, historical place lists, calendars,
themes, heraldry artwork, name dictionaries, translations, reference datasets — should be
installable separately instead of being compiled into the app. A **data pack** is a folder of
such data plus a `manifest.json`. Packs are **declarative only**: they never contain or run
code, and Lineage never downloads them on its own.

## Categories

`category` in the manifest is one of:

| Value | `PackCategory` |
|---|---|
| `gazetteer` | `Gazetteer` |
| `historical-places` | `HistoricalPlaces` |
| `custom-calendars` | `CustomCalendars` |
| `themes` | `Themes` |
| `heraldry-assets` | `HeraldryAssets` |
| `name-dictionaries` | `NameDictionaries` |
| `localization` | `Localization` |
| `historical-reference-datasets` | `HistoricalReferenceDatasets` |

Features consume packs through `PackManager::active_in(category)` and
`PackManager::read_file(id, path)` (which re-verifies the file's SHA-256 on every read). The first
consumer is place autocomplete, which reads `gazetteer` packs (v0.4.4-alpha; complete US packs in `packs/` since v0.4.5-alpha); their data format
is described in [gazetteer-packs.md](gazetteer-packs.md).

## Manifest format (`pack_format_version` 1)

```json
{
  "pack_format_version": 1,
  "id": "uk-historic-counties",
  "name": "UK Historic Counties",
  "version": "1.2.0",
  "category": "historical-places",
  "description": "Pre-1974 county boundaries of England, Scotland and Wales.",
  "author": "Example Gazetteer Project",
  "license": "CC-BY-4.0",
  "attribution": "Contains data from the Example Gazetteer Project.",
  "min_app_version": "0.4.3-alpha",
  "dependencies": [{ "id": "uk-base-places", "min_version": "1.0.0" }],
  "conflicts": ["uk-counties-legacy"],
  "files": [
    { "path": "counties/england.csv", "sha256": "<64 lower-case hex digits>", "size": 48213 },
    { "path": "counties.json", "sha256": "<…>", "size": 1024 }
  ]
}
```

| Field | Rules |
|---|---|
| `pack_format_version` | Required. `1 ..= PACK_FORMAT_VERSION`. Read **before** the rest of the schema, so a newer pack reports "format N is not supported" rather than a schema error. |
| `id` | Required. `[a-z0-9][a-z0-9._-]*`, ≤ 64 bytes; also the storage folder name, so it can never be `.`/`..` or hidden. |
| `name`, `author`, `license` | Required, non-blank, bounded, no control characters. `license` is an SPDX id or free text. |
| `version` | Required SemVer 2.0 (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`), compared with SemVer precedence (`PackVersion`). |
| `description`, `attribution` | Optional, ≤ 2000 characters. Attribution is shown in the dialog. |
| `min_app_version` | Optional SemVer; the pack is incompatible with older Lineage builds. Note SemVer precedence: `0.4.3-alpha` < `0.4.3`. |
| `dependencies` | Optional, ≤ 32, `{ id, min_version? }`, no duplicates, not itself. |
| `conflicts` | Optional, ≤ 32 ids, not itself, not also a dependency. Either side declaring a conflict is enough. |
| `files` | Required, ≥ 1. Every data file with its relative `path`, lower-case hex `sha256` and byte `size`. |

Unknown fields are refused (`deny_unknown_fields`): new fields mean a new `pack_format_version`.

## Trust boundary and limits

Everything in a pack is untrusted. `verify_dir` checks, in order: the folder is a real directory
(not a link); `manifest.json` is a regular file within the manifest limit and validates; the
folder tree contains no symlinks, special files or undeclared files (`.DS_Store`, `Thumbs.db`
and `desktop.ini` are ignored and never copied); every declared file exists with its declared
size (checked from metadata before reading; reads are capped); its SHA-256 matches; and its
content passes `check_content`.

**Paths** (`validate_pack_path`): relative, `/`-separated; components of `[A-Za-z0-9._-]` that
do not start with `.`; no `..`, `.`, empty components, leading `/`, backslashes, `:` (drive
letters, streams), case-insensitive duplicates, a path that is both file and folder, or
`manifest.json` itself; length ≤ 200, depth ≤ 8.

**File types**: only `ALLOWED_EXTENSIONS` (`json geojson csv tsv txt md ftl po png jpg jpeg
webp`). Executable, script, library, installer, HTML and archive extensions
(`EXECUTABLE_EXTENSIONS`) get a dedicated "looks executable" error.

**SVG is refused** (`ACTIVE_DOCUMENT_EXTENSIONS`: `svg svgz xml xhtml xsl xslt`). SVG and other
XML documents can carry active content in forms substring filtering misses — namespace-prefixed
elements (`<s:script>` with `xmlns:s` bound to the SVG namespace), entity-encoded URLs
(`&#x6a;avascript:`), event attributes and embedded HTML. Until Lineage has a structural
sanitizer (entity decoding, namespace-aware element / attribute allow-list, URI scheme checks,
rejection of unparseable XML), heraldry artwork ships as PNG / JPEG / WebP. Text files that
are markup documents are refused too, so the rule cannot be bypassed by renaming: after a BOM,
whitespace and any leading `<!-- … -->` comments, an unterminated comment, `<?…` (XML
declaration / processing instruction), `<!…` (`DOCTYPE`, `CDATA`) or an element tag (`<svg`,
namespace-prefixed `<s:svg`, any `<name`) is rejected. Markup later in a text file
(`Lion <rampant>`) is unaffected.

**Content** (`check_content`): refuses ELF, PE (`MZ`), Mach-O, WebAssembly, `#!` scripts and
zip/gzip archives by magic number regardless of extension; text types must be UTF-8 without NUL
(JSON must parse) and must not be a renamed markup document; PNG / JPEG / WebP must carry their
signatures.

**Resource limits** (`PackLimits::default()`):

| Limit | Default |
|---|---|
| manifest | 256 KiB |
| files per pack | 512 |
| per file | 32 MiB |
| total pack | 128 MiB |
| path length / depth | 200 bytes / 8 |
| dependencies, conflicts | 32 each |

The directory walk also stops after `4 × max_files + 64` entries so a huge folder cannot stall it.

## Storage and lifecycle

`PackStore` is one local folder; each pack lives in `<root>/<id>/` holding exactly its manifest
and declared files.

- **Install / update** (`install_from_dir`): the source is read **once**. In that single pass
  the manifest is validated and each declared file is size-checked, hashed and content-checked,
  and the exact verified bytes are written into `<root>/.staging-install-…`. From then on only
  the staged copy is used: it is fully verified again, it must equal the streamed manifest, and
  *its* id selects the target `<root>/<id>` and its manifest the compatibility check. Changing
  the source during an install (even to a pack with another id) can therefore never install one
  pack under another's id or delete an unrelated pack; tampering with the staged copy fails the
  second verification. Then swap. For an update the old folder is
  renamed to `.previous-<id>`, the staging folder renamed into place, and the previous version
  deleted only after that succeeded (restored if the swap fails). Any failure before the swap
  leaves the store untouched — a failed update keeps the installed version.
- **Recovery** (`recover`, run by `PackManager::open` and the app's refresh): restores a
  `.previous-<id>` whose `<id>` is missing (a crash mid-swap) and deletes leftover
  `.staging-*` / `.removing-*` folders.
- **Remove** (`remove`): renames the folder to `.removing-<id>-…`, then deletes it. A symlink
  planted in the store is unlinked, never followed.
- **Listing** (`list`): every non-hidden folder, sorted, fully re-verified, with a
  `PackStatus`: `Verified`, `InvalidManifest`, `IntegrityFailed` (missing / altered / undeclared
  / linked file, folder name ≠ manifest id) or `Incompatible`. Damaged packs keep their manifest
  details so the dialog can show and remove them.

## Enabled set and resolution

`PackManager` adds the user's enabled ids (the preference) on top of a store. Resolution is
deterministic — it depends only on installed packs and the requested ids, never on the order
they were enabled:

1. A requested pack must be installed and `Verified`; otherwise its issue is `NotInstalled`
   or `Unusable`.
2. Packs on a dependency cycle are refused (`DependencyCycle`).
3. Each dependency must be active and at least `min_version`; packs whose dependencies drop out
   drop out too, to a fixed point (`MissingDependency`).
4. Conflicts are settled in id order: the lower id stays active (`Conflict`).

Steps 3–4 repeat until stable. Interactively, `enable(id)` enables the pack plus its
dependencies (returned dependencies first) and refuses — changing nothing — on a missing / too
old / unusable dependency, a cycle, or a conflict with an active pack. `disable(id)` also
disables every enabled dependent; `remove(id)` disables and deletes. `load_order()` lists active
packs dependencies first, ties by id. Ids requested but not installed are kept in the
preference, so switching the storage folder back restores them.

## App integration

- **Preferences** (eframe storage, next to `lineage.enabled_modules`):
  `lineage.enabled_packs` (comma-separated ids; invalid ids are dropped) and
  `lineage.pack_storage_dir` (empty = default). Neither is ever written into a `.lineage` file.
- **Default folder**: `packs` inside eframe's app data folder
  (`~/Library/Application Support/lineage/packs`, `~/.local/share/lineage/packs`,
  `%APPDATA%\lineage\data\packs`). Nothing is created until the first install.
- **Start-up** (`main.rs`): default folder → stored folder → stored ids → `refresh_packs()`
  (recover + scan + verify).
- **Data Packs… dialog**: View → Data Packs… (native menu) and View → Preferences → Data Packs…
  (ribbon). A modal with a scrolling list that fits the 640 × 400 minimum window: storage
  folder with **Change Folder…** / **Use Default Folder**, **Install from Folder…**, **Refresh**,
  and for each pack its name, category, version, id, author, license, attribution, description,
  dependencies, conflicts, a status line (✔ verified · enabled / disabled, or ⚠ integrity,
  compatibility, manifest or dependency / conflict problem), an enable checkbox (disabled for
  unusable packs unless already on, so it can be switched off) and **Remove…** with an inline
  confirmation. Enabled ids not in the current folder are listed as kept for later. The dialog
  re-scans the folder whenever it opens.

## No network

`packs.rs` contains no networking code and the app only installs from folders the user picks
in a native folder dialog. A future remote catalogue must ask the user explicitly before any
fetch and must still go through `install_from_dir`'s verification.

## Not in this release

- Single-file bundles (`.zip`): refused as archives today. A future bundle format would be
  unpacked into a staging folder by a pure-Rust reader with the same limits, then verified with
  `verify_dir`.
- Signatures: integrity is checked against the manifest, which is not itself signed.
