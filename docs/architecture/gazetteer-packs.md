# Offline gazetteer packs

Status: adopted in v0.4.4-alpha (TASK-0124, ROADMAP 7.4).
Code: `crates/lineage-core/src/gazetteer_packs.rs` (data format, loader, cache),
`crates/lineage-core/src/places.rs` (`PlaceIndex`, `suggest_places_with`),
`crates/lineage-app/src/app.rs` (`place_completer`, Data Packs… status line).
Tests: `crates/lineage-core/tests/gazetteer_packs.rs`, `places::tests`,
`app::tests::*gazetteer*`. Fixtures: `crates/lineage-core/tests/fixtures/gazetteer_packs/`.

## Why

The built-in gazetteer (`places.rs`, about 3,800 places) covers major places only. Genealogists
need small towns, US counties and populated places, regional lists and the names places had
when their ancestors lived there. These ship as [data packs](data-packs.md) of category
`gazetteer` that the user installs and enables. Autocomplete uses them immediately, and the
places are not compiled into the app.

## Pack layout

A gazetteer pack is an ordinary data pack (`manifest.json` with `"category": "gazetteer"`; every
file checksummed). Every declared `.json` file is a gazetteer data file. Other declared files,
such as a `README.md` or a licence text, are ignored. A gazetteer pack with no `.json` file is
reported as having no data.

## Data format (`gazetteer_format` 1)

```json
{
  "gazetteer_format": 1,
  "dataset": {
    "name": "US Census Gazetteer (sample)",
    "version": "2023.1",
    "source": "US Census Bureau Gazetteer Files (public domain)",
    "published": "2023-09-01"
  },
  "entries": [
    {
      "name": "Ottumwa", "kind": "city",
      "admin2": "Wapello County", "admin1": "Iowa", "country": "United States",
      "lat": 41.02, "lon": -92.4113
    },
    {
      "name": "Istanbul", "kind": "city", "country": "Turkey",
      "aliases": ["Constantinople", "Byzantium"],
      "note": "Officially Istanbul since 1930"
    },
    {
      "name": "Ottawa", "admin1": "Ontario", "country": "Canada",
      "aliases": ["Bytown, Canada West"]
    }
  ]
}
```

| Field | Rules |
|---|---|
| `gazetteer_format` | Required, `1` (`GAZETTEER_FORMAT_VERSION`). It is read before the rest of the file, so a newer file reports "uses gazetteer format N" instead of a schema error. |
| `dataset` | Optional `{ name, version, source?, published? }`: the upstream dataset and its version / vintage. Kept for display with the manifest's `attribution` and `license`. |
| `entries[].name` | Required: the place's current name. Must not contain commas. |
| `admin2`, `admin1`, `country` | Optional administrative levels (county or equivalent; state, province or constituent country; country). Must not contain commas. |
| `display` | Optional canonical text that overrides the generated one. May contain commas, but every comma-separated part must be non-blank (`,,`, `A,,B` and `A, B,` are refused). |
| `kind` | Optional free text (`city`, `town`, `county`, `state`, `country`, …), shown next to the suggestion. |
| `aliases` | Optional, at most 32. Historical names and other spellings. An alias **without** a comma replaces the name, so `Leningrad` for `Saint Petersburg, Russia` matches as `Leningrad, Russia`. An alias **with** commas is a complete alternative place (`Bytown, Canada West`), and every part must be non-blank (`Town,, Country` is refused). |
| `lat`, `lon` | Optional decimal degrees (WGS 84). Both or neither; −90..90 and −180..180, finite. |
| `note` | Optional free text, such as when the place was renamed. |

Unknown fields are refused. `kind` and `note` are free text and may contain commas. Text fields are non-blank, at most 300 characters and free of
control characters. A pack holds at most 500,000 places across all its files.

The **canonical text** of a place is `display` or `name, admin2, admin1, country` with empty
levels left out. That gives full genealogical jurisdictions, most specific first, like the
built-in gazetteer: `Springfield, Windsor County, Vermont, United States`. Whitespace is collapsed
and casing is kept as written.

## Matching

`suggest_places_with(query, tree_places, &index, limit)` ranks exactly as `suggest_places` did:

1. Places already in the tree come first, as before.
2. Gazetteer matches come next: a match at the start, then at a word start, then part by part
   (`springfield, vt`, with postal abbreviations), then inside a word. Ties are broken by name,
   then curation order. Pack places come before base places, in pack load order.
3. Typo-tolerant matches come only when slots are left, with the same conservative budget as
   before (none under four letters, one typo for 4–5 letters, two from six).

**Aliases** are extra search keys of a place. A suggestion always shows the canonical text and
reports the alias in `PlaceSuggestion::matched_alias`. The app shows it as
`as “Constantinople” · city · Historical Place Names (sample)`. When a place matches through both
its name and an alias, the name wins. Typing an alias exactly (`Constantinople, Turkey`) still
offers the current name.

**Disambiguation** comes from the administrative levels. Every Springfield appears with its
county, state and country, and a part-by-part query picks one. A pack place whose canonical
text equals a base place (ignoring case and spacing) replaces it, so the place carries the
pack's details and is listed once.

Suggestions from packs have `source: PlaceSource::Pack` and `pack: Some(PackPlace)` with the
pack id and name, kind, coordinates, aliases and note. `PlaceIndex::pack_place(text)` looks up
the same details for a place text.

## Index

`PlaceIndex` holds the places plus one key per canonical text and alias:

- **Word-start index.** Every position that starts a word in a key is stored once in an array
  sorted by the suffix from that position. Prefix and word-prefix matches are a binary-searched
  range. A part-by-part match must start its first query part at a word start, either as typed
  or as its abbreviation's expansion, so it comes from the same lookup. Matches inside a word
  rank after all of those, so they are only searched for (a linear scan) while the indexed
  matches leave free slots. A unit test checks that this returns exactly what a full scan
  returns.
- **Typo pre-filter.** Each key has a 64-bit letter signature: ASCII letters and digits get one
  bit each, and other characters share the remaining bits. A typo can drop at most one of the
  query's letters, so a key missing more of them than the query's typo budget allows is
  skipped without running the edit-distance check. Abbreviation parts are excluded because they
  match their expansion. This filter is exact: it never drops a typo match (unit-tested).
- The base gazetteer's index is built once. `PlaceIndex::with_base(records)` puts pack places
  in front of it.

## Loading, caching, fallback

- `load_gazetteer_packs(&PackManager)` reads the active gazetteer packs in load order through
  `PackManager::read_file`, which re-checks every file's size and SHA-256. A pack that fails to
  read, parse or validate is left out entirely and listed in `GazetteerLoad::errors`. The other
  packs still load. With no usable pack, the index is the shared base index and nothing is
  rebuilt.
- `GazetteerCache` makes loading lazy. Nothing is read until the first `get`. The cache key is
  the pack folder plus each active gazetteer pack's id and complete verified manifest (version,
  name, author, license, attribution, description, and every file's path and SHA-256), taken
  from the manager's in-memory manifests without disk access. Changing only metadata, such as a
  new name or license at the same version, therefore reloads the pack too. Enabling, disabling,
  installing, updating or removing a gazetteer pack, or switching the folder, changes the key,
  and the next `get` reloads. With no active gazetteer pack, `get` returns the base gazetteer
  without reading anything. `invalidate()` forces a reload. Call it after every re-scan
  (`PackManager::refresh`), as `LineageApp::refresh_packs` does: a pack whose read failed and
  whose file was then restored has an unchanged manifest, so only the re-scan plus `invalidate()`
  retries it.
- A pack whose files are damaged after installation fails its checksum on the next load and
  falls back. The next re-scan (`PackManager::refresh`) marks it `IntegrityFailed`, and the
  manager deactivates it.

## App integration

- `LineageApp::place_completer()` combines the tree's places, the current place index from
  `GazetteerCache::get(&self.packs)`, and a per-query memo. egui requests suggestions on every
  frame a field is focused, so the memo keeps repeated frames from rerunning a search.
- When a pack is left out, the status bar says so once per load, for example
  `Gazetteer pack “…” could not be used (…); place suggestions use the other packs and the
  built-in gazetteer`.
- In **Data Packs…**, each enabled gazetteer pack gets one more line. A working pack shows
  `11 places in place suggestions · Dataset: US Census Gazetteer (sample) 2023.1 (…)`. A pack
  that was left out shows `⚠ Place data not used: … — place suggestions fall back to the
  built-in gazetteer`.

## No network

Gazetteer packs come only from local folders the user installs. Loading reads only the pack
folder, and nothing here opens a network connection.

## Fixtures and line endings

`tests/fixtures/gazetteer_packs/us-counties-sample` contains US counties and populated places
with coordinates, Springfields in several states, and county and town aliases.
`regional-historical-sample` contains cities with historical names, comma aliases and a
country with alternative names. Their manifests carry SHA-256s of the LF bytes.
`.gitattributes` forces LF on checkout (`eol=lf`), and the tests also normalise `\r\n` when
copying fixtures, so Windows runners using `core.autocrlf` still verify them.
