# `.lineage` schema versioning and compatibility

Status: adopted in v0.4.1-alpha (TASK-0121, ROADMAP 7.1).
Code: `crates/lineage-core/src/file.rs`. Tests: `crates/lineage-core/tests/schema_migration.rs`
and the fixtures in `crates/lineage-core/tests/fixtures/schemas/`.

## Two version numbers, deliberately separate

| What | Where | Changes when |
|---|---|---|
| **Release version** | `APP_VERSION` (`LINEAGE_RELEASE_VERSION` at build time, else `CARGO_PKG_VERSION`); shown in About and written to GEDCOM `HEAD.SOUR.VERS` | Every release |
| **Schema version** | `FORMAT_VERSION` in `file.rs`; the `"version"` field of every `.lineage` file | Only when the on-disk contract changes |

The release version is never written to `.lineage` files, and the schema version never follows
the release number. Many releases share one schema version.

| Constant | Value | Meaning |
|---|---|---|
| `FORMAT_VERSION` | `2` | The schema every save writes |
| `MIN_SUPPORTED_VERSION` | `1` | The oldest schema this build reads |

## Schema history

| Version | Written by | Content |
|---|---|---|
| 1 | Lineage up to 0.4.0-alpha | `format`, `version`, `next_id`, `people`, `parent_child`, `partners`. Optional fields added over time (places, marriage details, name parts, house, title, ruler) are omitted when empty. Readers dropped unknown fields. |
| 2 | Lineage 0.4.1-alpha and later | Same records as v1. New contract: readers **must preserve unknown fields** at the document, person, parent-link and partner-link level. From 0.4.11-alpha, an optional document-level `home_person` (a person id) is written only when a Home Person is set; no schema bump, since it is optional and older builds keep it as an unknown field. A dangling `home_person` is a load error. |

## Backward compatibility (older files, newer Lineage)

- Every schema version from `MIN_SUPPORTED_VERSION` to `FORMAT_VERSION` loads.
- Loading reads `format` and `version` from the raw JSON first. An older document then goes
  through the **migration pipeline**: one step per version (`MIGRATIONS` in `file.rs`), each
  turning schema *N* JSON into schema *N + 1* JSON. The pipeline stamps each new version. It
  runs before the typed parse, so each step only has to know its own two versions.
- Steps are pure functions of the input JSON, so migration is **deterministic**. A current-version
  document goes through no steps, so migration is **idempotent**. v1 → v2 changes no records,
  only the version number. The fixtures check this byte for byte.
- `from_json_with_report` / `load_with_report` return a `MigrationReport`: source and target
  version, the steps applied, and how many unknown fields were kept. `from_json`, `load` and
  `load_or_recover` keep their signatures and migrate silently.
- **Loading never writes.** An older file changes on disk only when the user saves it, or when
  `migrate_file` is called explicitly (that does nothing if the file is already current).
- **Pre-migration backup.** Before a save overwrites a readable older-schema file, its original
  bytes are copied to `<name>.lineage.v<N>.bak` (`pre_migration_backup_path`), along with the
  usual `<name>.lineage.bak`. The copy is created only if none exists yet (no-clobber rename), so
  later saves, and later upgrades of a file restored from it, never replace it. If any backup
  cannot be written, the save is aborted and the file is left untouched. `save_with_report`
  returns what was preserved (`pre_migration_backup_created` is false when an earlier copy was
  kept). The app's status bar names the file that really holds the overwritten original: the
  versioned copy if this save created it, otherwise `<name>.lineage.bak`.
- After an upgrade, older Lineage builds can no longer open the saved file: they refuse it as a
  newer version. Opening `<name>.lineage.v1.bak` in such a build (after renaming it) gets the
  original back.
- Dropping support for an old schema means raising `MIN_SUPPORTED_VERSION` and removing its
  step. That is a breaking change and needs a release note.

## Forward compatibility (newer files, older Lineage)

- A file whose `version` is above `FORMAT_VERSION` is refused with
  `FileError::UnsupportedVersion(v)`, whatever its records look like. The message asks the user
  to update Lineage.
- `is_recoverable()` is `false` for it. The file is not damaged, so it is **never replaced by an
  older backup** (`recover_from_backup` and `load_or_recover` decline it, and the app offers no
  recovery).
- `save` **never overwrites a newer-schema file**: it fails with `FileError::WouldDowngrade(v)`
  before writing anything, including backups. The user is told to save under another name.
- Version `0`, a missing `version`, or a non-integer `version` is damage (`FileError::Invalid`),
  so recovery from the backup is offered for it.

## Unknown-field preservation

Version 2 lets newer minor releases and future modules add fields without a schema bump, so that
the older v2 builds in between do not lose them:

- Keys this build does not know are collected into `Extensions`
  (`BTreeMap<String, serde_json::Value>`, via `#[serde(flatten)]`) on the document (`FileRepr` →
  `TreeDocument::extensions()`), each person (`Person::extensions()`), each parent link
  (`TreeDocument::parent_link_extensions`) and each partner link
  (`TreeDocument::partner_link_extensions`, keyed by the unordered pair).
- On save they are written back after the known fields, with keys in sorted order. A file written
  by Lineage therefore round-trips byte for byte (see `v2_with_unknown_fields.lineage`). A file
  written by another tool keeps all of its data, but its key order may change.
- A partner link is unordered, but unknown fields may refer to its endpoints by position (for
  example `a_role` / `b_role`). So a partner link that carries unknown fields is written back
  with `a` and `b` in the order the file gave them (`TreeDocument::partner_link_endpoints`), not
  lowest id first. Editing the marriage, undo and redo all keep that order. Links without unknown
  fields are still written lowest id first.
- Editing a person keeps that person's extensions. Removing a link, or deleting a person, drops
  the extensions attached to those links and that person. Re-creating a link does not bring
  them back.
- Unknown fields are not exported to GEDCOM and do not affect layout, search or validation.

**Rule for new fields.** A new *optional* field that older v2 builds can safely carry around
without understanding it does not need a schema bump: give it `#[serde(default)]` and omit it
when empty. A change that older builds would misinterpret, or that would break the tree if they
preserved it blindly, needs a new `FORMAT_VERSION`. Examples are renaming or retyping a field,
changing what an existing field means, or adding a field that constrains other records. Such a
change also needs a migration step and a fixture.

## Checklist for a schema bump

1. Increase `FORMAT_VERSION`. Add a `Migration { from: N, .. }` step and document it in the
   history table above.
2. Add `vN_*.lineage` fixtures for files the previous release writes. **Never edit a released
   fixture.**
3. Extend `schema_migration.rs`: content survives, determinism, idempotence, `.vN.bak` creation.
4. Mention in the release notes that saved files will not open in older releases.
