# Modular feature & capability engine

Status: adopted in v0.4.2-alpha (TASK-0122, ROADMAP 7.2).
Code: `crates/lineage-core/src/modules.rs` (registry), `crates/lineage-core/src/card.rs`
(`CardFeatures`), `crates/lineage-core/src/render_export.rs` (`ExportOptions`),
`crates/lineage-app/src/app.rs` (preferences, Modules… dialog, UI gating).

## Why

Lineage's core — people, relationships, the `.lineage` format, GEDCOM, layout — is for every
user. Features on top of it that only some people want (the Dynasty tools first) should not
clutter everyone's ribbon, inspector and cards. They are **opt-in modules**.

## Concepts

| Concept | Type | Role |
|---|---|---|
| Module | `ModuleDescriptor` | `id`, `name`, `version`, `description`, `dependencies`, `capabilities`, `default_enabled`, `api_version`, `data_fields` |
| Capability | `Capability("dynasty.ribbon")` | A named feature a module provides. UI code checks capabilities, not module ids. |
| Registry | `ModuleRegistry` | Every module this build knows (`ModuleRegistry::builtin()`), sorted by id |
| Enabled set | `ModuleSet` | The modules switched on, and the union of their capabilities. Only the registry builds or changes one, so it is always dependency-consistent. |
| Resolution | `Resolution` | Result of turning stored ids into a `ModuleSet`: the set plus `unknown` ids and `rejected` modules with their `ModuleError` |

## Rules

**Deterministic initialisation.** Descriptors are kept in id order.
`initialization_order(&set)` is a topological order — dependencies first, ties broken by id — so
the same preference always produces the same order.

**Dependency resolution.**
- `enable(set, id)` enables `id` and its transitive dependencies (returned dependencies first).
  An unknown id, a missing dependency (`MissingDependency`) or a cycle (`DependencyCycle`) is an
  error and leaves `set` unchanged.
- `disable(set, id)` disables `id` *and every enabled module that depends on it*, so no enabled
  module is ever left without its dependencies. Disabling something that is off is a no-op.
- `dependents(id)` lists who would be switched off with it (shown in the dialog as
  "Required by").

**Unknown and incompatible modules never break start-up.** `resolve(ids)` trims and
de-duplicates the stored ids, enables what it can and *reports* the rest:
`unknown` (e.g. written by a newer Lineage) and `rejected` (known but its dependencies are
unavailable). `register` refuses invalid ids (`[a-z0-9._-]`, ≤ 64 bytes), duplicates and
descriptors whose `api_version` differs from `MODULE_API_VERSION`.

**Versioned adapter boundary.** `MODULE_API_VERSION` (currently `1`) versions the descriptor
shape and capability semantics. A descriptor written for another version is rejected with
`IncompatibleApi` rather than half-loaded. Bump it only when an older descriptor would
misbehave under the new rules.

## Core data vs module metadata

A module **never owns stored data**. Fields a module presents stay in core `PersonData` and are
read, written and preserved by the core file format regardless of module state. For Dynasty
these are `house`, `title` and `is_ruler` (declared, for documentation, in
`ModuleDescriptor::data_fields`).

Which modules are enabled is an **app preference** (eframe storage key
`lineage.enabled_modules`, comma-separated ids). It is never written into a `.lineage` file, so
enabling or disabling a module cannot alter, drop or migrate anything in a tree, and is not an
undo step. Opening and saving a tree with Dynasty off writes byte-identical output.

Rendering takes the module state as plain options so core stays GUI-free:
`CardFeatures { dynasty }` (built with `CardFeatures::from_modules`) for card text, and
`ExportOptions { card }` for SVG / PNG / PDF exports (`export_tree_with`,
`save_tree_export_with`, `missing_glyphs_with`). The older functions keep every decoration on,
so existing callers behave as before.

## The Dynasty module

| | |
|---|---|
| id | `dynasty` |
| default | **off** |
| data fields | `house`, `title`, `is_ruler` |

| Capability | Gates |
|---|---|
| `dynasty.ribbon` | Explore → Dynasty ribbon group (Succession, House Filter) |
| `dynasty.inspector` | Inspector "Dynasty & Title" section (House, Title / Epithet, Ruler / Succession) |
| `dynasty.card-visuals` | House accent bars, ruler crowns and "title · house" lines on canvas cards and image exports; the name's crown inset |
| `dynasty.succession` | The Succession highlight (outlines and connectors) |
| `dynasty.house-filter` | Showing only one house |

When the module is switched off while a house filter or the Succession highlight is active, the
app clears both (`apply_modules`), re-lays out and fits the whole tree, so a hidden control can
never leave the user stuck in a filtered or highlighted view. The commands themselves also
refuse to turn on while their capability is off. Re-enabling shows everything immediately and
does not restore the old filter.

## App integration

- **Preferences.** `main.rs` reads `lineage.enabled_modules` and calls
  `set_enabled_modules_from_storage`; `eframe::App::save` writes
  `enabled_modules_for_storage()`. Unknown stored ids are kept aside and written back, so
  running an older build does not erase a newer build's choices.
- **Modules… dialog.** View → Modules… (native menu) and View → Preferences → Modules… (ribbon)
  open a modal listing each registered module with version, id, description, dependencies,
  dependents and an on/off checkbox; unknown stored ids are listed as "not available in this
  version".
- **Ribbon.** `RibbonGroup::requires` holds an optional capability; `RibbonTab::visible_groups`
  drops groups whose capability is off.

## Adding a module

1. Add a `pub mod <name>` in `modules.rs` with its `ID`, `Capability` constants and
   `descriptor()`; register it in `ModuleRegistry::builtin()`.
2. Keep any stored data in core types (with the file format's preservation rules); list it in
   `data_fields`.
3. Gate each UI surface on a capability (`self.modules.has(cap)`), and clear any view state the
   module owns in `LineageApp::apply_modules` when its capability goes away.
4. Test default state, enable/disable, cleanup on disable and data preservation while disabled.

## Tests

- Core (`modules.rs`): built-in defaults, sorted descriptors, invalid / duplicate / incompatible
  registration, dependency-first enabling, cascading disable, unknown ids, missing dependencies
  and cycles, deterministic initialisation order. `card.rs` / `render_export.rs`: plain cards and
  exports omit dynasty marks without touching the document.
- App (`app.rs`): Dynasty hidden by default and shown/hidden live; house filter and succession
  cleared on disable; Modules… dialog from menu and ribbon; preference persistence with unknown
  ids; `.lineage` open/edit/save with Dynasty off preserves `house`, `title`, `is_ruler`
  (unchanged save is byte-identical); image exports follow the module.
