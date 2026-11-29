//! Offline gazetteer packs: the pack data format, prefix / fuzzy / alias
//! matching with administrative disambiguation and coordinates, lazy
//! loading, cache invalidation on enable / disable / update / remove, and
//! fallback to the bundled base gazetteer.

use std::fs;
use std::path::{Path, PathBuf};

use lineage_core::{
    sha256_hex, suggest_places, suggest_places_with, GazetteerCache, GazetteerError,
    GazetteerPackData, PackCategory, PackManager, PackStore, PlaceIndex, PlaceRecord, PlaceSource,
    PlaceSuggestion,
};
use serde_json::{json, Value};

const APP: &str = "0.4.5-alpha";
const US: &str = "us-counties-sample";
const HISTORICAL: &str = "regional-historical-sample";
const LIMIT: usize = 8;

fn fixture_dir(id: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gazetteer_packs")
        .join(id)
}

/// A fixture file's text with LF line endings, whatever the checkout did
/// (the manifests' checksums are of the LF bytes).
fn fixture_text(id: &str, file: &str) -> String {
    fs::read_to_string(fixture_dir(id).join(file))
        .unwrap()
        .replace("\r\n", "\n")
}

/// Copies a fixture pack into `parent`, normalising line endings.
fn copy_fixture(parent: &Path, id: &str) -> PathBuf {
    let dir = parent.join(format!("src-{id}"));
    fs::create_dir_all(&dir).unwrap();
    for entry in fs::read_dir(fixture_dir(id)).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        fs::write(dir.join(&name), fixture_text(id, &name)).unwrap();
    }
    dir
}

/// Writes a gazetteer pack with one `places.json` holding `data`.
fn write_pack(parent: &Path, id: &str, version: &str, data: &Value) -> PathBuf {
    let dir = parent.join(format!("src-{id}-{version}"));
    fs::create_dir_all(&dir).unwrap();
    let bytes = serde_json::to_vec_pretty(data).unwrap();
    fs::write(dir.join("places.json"), &bytes).unwrap();
    let manifest = json!({
        "pack_format_version": 1,
        "id": id,
        "name": format!("Pack {id}"),
        "version": version,
        "category": "gazetteer",
        "author": "Lineage tests",
        "license": "CC0-1.0",
        "files": [{"path": "places.json", "sha256": sha256_hex(&bytes), "size": bytes.len()}],
    });
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    dir
}

struct Env {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    manager: PackManager,
}

/// A store with both fixture packs installed (none enabled).
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let store = tmp.path().join("store");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&store).unwrap();
    let mut manager = PackManager::open(PackStore::new(&store), APP).unwrap();
    for id in [US, HISTORICAL] {
        manager.install_from_dir(&copy_fixture(&src, id)).unwrap();
    }
    Env {
        _tmp: tmp,
        src,
        manager,
    }
}

fn enabled(ids: &[&str]) -> Env {
    let mut e = env();
    for id in ids {
        e.manager.enable(id).unwrap();
    }
    e
}

fn texts(s: &[PlaceSuggestion]) -> Vec<&str> {
    s.iter().map(|s| s.text.as_str()).collect()
}

fn suggest(cache: &mut GazetteerCache, m: &PackManager, q: &str) -> Vec<PlaceSuggestion> {
    suggest_places_with(q, &[], &cache.get(m).index, LIMIT)
}

#[test]
fn fixture_packs_parse_and_validate() {
    let us =
        GazetteerPackData::from_json("places.json", fixture_text(US, "places.json").as_bytes())
            .unwrap();
    assert_eq!(us.entries.len(), 11);
    let dataset = us.dataset.as_ref().unwrap();
    assert_eq!(dataset.version, "2023.1");
    assert_eq!(
        us.entries[1].display_text(),
        "Ottumwa, Wapello County, Iowa, United States"
    );
    let historical = GazetteerPackData::from_json(
        "places.json",
        fixture_text(HISTORICAL, "places.json").as_bytes(),
    )
    .unwrap();
    assert!(historical
        .entries
        .iter()
        .any(|e| e.display_text() == "Istanbul, Turkey"
            && e.aliases.contains(&"Constantinople".to_owned())));

    let e = env();
    for id in [US, HISTORICAL] {
        assert!(e.manager.get(id).unwrap().status.is_usable(), "{id}");
    }
}

#[test]
fn invalid_gazetteer_data_is_refused_with_a_reason() {
    let parse = |v: Value| {
        GazetteerPackData::from_json("p.json", &serde_json::to_vec(&v).unwrap()).unwrap_err()
    };
    let one = |entry: Value| parse(json!({"gazetteer_format": 1, "entries": [entry]}));
    assert!(matches!(
        parse(json!({"gazetteer_format": 2, "entries": []})),
        GazetteerError::UnsupportedFormat { found: 2, .. }
    ));
    assert!(matches!(
        parse(json!({"places": ["x"]})),
        GazetteerError::Parse { .. }
    ));
    assert!(matches!(
        parse(json!({"gazetteer_format": 1, "entries": [], "extra": 1})),
        GazetteerError::Parse { .. }
    ));
    for (entry, why) in [
        (json!({"name": ""}), "blank"),
        (json!({"name": "A, B"}), "comma"),
        (json!({"name": "A", "admin1": "B, C"}), "comma"),
        (json!({"name": "A", "lat": 10.0}), "together"),
        (json!({"name": "A", "lat": 91.0, "lon": 0.0}), "latitude"),
        (json!({"name": "A", "lat": 0.0, "lon": -181.0}), "longitude"),
        (json!({"name": "A\u{7}"}), "control"),
        (json!({"name": "A", "aliases": [" "]}), "blank"),
    ] {
        let err = one(entry.clone());
        assert!(
            matches!(&err, GazetteerError::InvalidEntry { index: 1, reason, .. } if reason.contains(why)),
            "{entry}: {err}"
        );
    }
}

#[test]
fn pack_places_match_by_prefix_and_with_typos() {
    let e = enabled(&[US]);
    let mut cache = GazetteerCache::new();
    let s = suggest(&mut cache, &e.manager, "ottum");
    assert_eq!(texts(&s), ["Ottumwa, Wapello County, Iowa, United States"]);
    assert_eq!(s[0].source, PlaceSource::Pack);
    let pack = s[0].pack.as_ref().unwrap();
    assert_eq!(&*pack.pack_id, US);
    assert_eq!(&*pack.pack_name, "US Counties & Places (sample)");
    assert_eq!(pack.kind.as_deref(), Some("city"));

    // Word prefix: the county itself (a prefix match) first, then places in it.
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "wapello"))[..3],
        [
            "Wapello County, Iowa, United States",
            "Eldon, Wapello County, Iowa, United States",
            "Ottumwa, Wapello County, Iowa, United States",
        ]
    );
    // Part by part with postal abbreviations.
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "caro, mi")),
        ["Caro, Tuscola County, Michigan, United States"]
    );
    // Typos.
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "otumwa"))[0],
        "Ottumwa, Wapello County, Iowa, United States"
    );
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "tuscloa"))[..2],
        [
            "Tuscola County, Michigan, United States",
            "Caro, Tuscola County, Michigan, United States"
        ]
    );
    // ... but conservatively: short words never match fuzzily.
    assert!(suggest(&mut cache, &e.manager, "otw").is_empty());
    assert!(suggest(&mut cache, &e.manager, "qqqqqq").is_empty());
}

#[test]
fn historical_aliases_find_the_current_place() {
    let e = enabled(&[US, HISTORICAL]);
    let mut cache = GazetteerCache::new();
    for (query, place, alias) in [
        ("constantinople", "Istanbul, Turkey", "Constantinople"),
        ("Byzan", "Istanbul, Turkey", "Byzantium"),
        ("leningrad", "Saint Petersburg, Russia", "Leningrad"),
        ("petrograd, russia", "Saint Petersburg, Russia", "Petrograd"),
        ("danzig", "Gdańsk, Pomeranian Voivodeship, Poland", "Danzig"),
        ("pressburg", "Bratislava, Slovakia", "Pressburg"),
        ("reval", "Tallinn, Estonia", "Reval"),
        ("bombay", "Mumbai, India", "Bombay"),
        ("calcutta", "Kolkata, India", "Calcutta"),
        // An alias with commas is a whole alternative place.
        ("bytown", "Ottawa, Ontario, Canada", "Bytown, Canada West"),
        ("salisbury, rhod", "Harare, Zimbabwe", "Salisbury, Rhodesia"),
        // County and town aliases.
        (
            "dade county",
            "Miami-Dade County, Florida, United States",
            "Dade County",
        ),
        (
            "new amsterdam",
            "Manhattan, New York County, New York, United States",
            "New Amsterdam",
        ),
        (
            "ste. gen",
            "Sainte Genevieve, Sainte Genevieve County, Missouri, United States",
            "Ste. Genevieve",
        ),
        // Typos in an alias.
        ("constantinopel", "Istanbul, Turkey", "Constantinople"),
    ] {
        let s = suggest(&mut cache, &e.manager, query);
        let hit = s
            .iter()
            .find(|s| s.text == place)
            .unwrap_or_else(|| panic!("{query}: {:?}", texts(&s)));
        assert_eq!(hit.matched_alias.as_deref(), Some(alias), "{query}");
        assert_eq!(hit.source, PlaceSource::Pack);
    }
    // The current name matches without an alias.
    let s = suggest(&mut cache, &e.manager, "istanbul");
    assert_eq!(texts(&s), ["Istanbul, Turkey"]);
    assert_eq!(s[0].matched_alias, None);
    // Typing an alias exactly still offers the current name.
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "Constantinople, Turkey")),
        ["Istanbul, Turkey"]
    );
    // The base gazetteer knows none of these names.
    assert!(suggest_places("constantinople", &[], LIMIT).is_empty());
    assert!(suggest_places("leningrad", &[], LIMIT).is_empty());
}

#[test]
fn administrative_levels_disambiguate_places_of_the_same_name() {
    let e = enabled(&[US]);
    let mut cache = GazetteerCache::new();
    let s = suggest(&mut cache, &e.manager, "springfield");
    let all = texts(&s);
    for place in [
        "Springfield, Sangamon County, Illinois, United States",
        "Springfield, Windsor County, Vermont, United States",
        "Springfield, Delaware County, Pennsylvania, United States",
        "Springfield, Hampden County, Massachusetts, United States",
    ] {
        assert_eq!(
            all.iter().filter(|t| **t == place).count(),
            1,
            "{place} once in {all:?}"
        );
    }
    // A pack place replaces the identical base place (and carries its details).
    let il = s
        .iter()
        .find(|s| s.text.contains("Illinois"))
        .expect("Illinois");
    assert_eq!(il.source, PlaceSource::Pack);
    assert_eq!(
        il.pack.as_ref().unwrap().kind.as_deref(),
        Some("city"),
        "pack details"
    );
    // Base-only Springfields stay base places.
    let ma = s.iter().find(|s| s.text.contains("Massachusetts")).unwrap();
    assert_eq!(ma.source, PlaceSource::Gazetteer);
    // The state abbreviation picks one.
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "springfield, vt")),
        ["Springfield, Windsor County, Vermont, United States"]
    );
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "springfield, delaware")),
        ["Springfield, Delaware County, Pennsylvania, United States"]
    );
}

#[test]
fn coordinates_are_optional() {
    let e = enabled(&[US, HISTORICAL]);
    let mut cache = GazetteerCache::new();
    let load = cache.get(&e.manager);
    let istanbul = load.index.pack_place("istanbul,  turkey").unwrap();
    let c = istanbul.coordinates.unwrap();
    assert!((c.lat - 41.0082).abs() < 1e-9 && (c.lon - 28.9784).abs() < 1e-9);
    assert_eq!(
        istanbul.note.as_deref(),
        Some("Officially Istanbul since 1930")
    );
    let tallinn = load.index.pack_place("Tallinn, Estonia").unwrap();
    assert_eq!(tallinn.coordinates, None);
    let ottumwa = load
        .index
        .pack_place("Ottumwa, Wapello County, Iowa, United States")
        .unwrap();
    assert!(ottumwa.coordinates.is_some());
    // Base places have no pack details.
    assert!(load
        .index
        .pack_place("Chicago, Cook County, Illinois, United States")
        .is_none());
}

#[test]
fn attribution_and_dataset_versions_are_kept() {
    let e = enabled(&[US, HISTORICAL]);
    let mut cache = GazetteerCache::new();
    let load = cache.get(&e.manager);
    assert!(load.errors.is_empty(), "{:?}", load.errors);
    // Load order: by id (no dependencies).
    let ids: Vec<&str> = load.packs.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, [HISTORICAL, US]);
    let us = load.info(US).unwrap();
    assert_eq!(us.version, "1.0.0");
    assert_eq!(us.license, "CC0-1.0");
    assert!(us.attribution.as_deref().unwrap().contains("US Census"));
    assert_eq!(us.entries, 11);
    assert_eq!(us.datasets.len(), 1);
    assert_eq!(us.datasets[0].name, "US Census Gazetteer (sample)");
    assert_eq!(us.datasets[0].version, "2023.1");
    assert_eq!(us.datasets[0].published.as_deref(), Some("2023-09-01"));
    assert_eq!(load.index.pack_len(), 21);
    // Pack places identical to base places replace them.
    let base: std::collections::HashSet<&str> = lineage_core::gazetteer().collect();
    let replaced = load
        .index
        .texts()
        .take(21)
        .filter(|t| base.contains(t))
        .count();
    assert!(
        replaced >= 4,
        "Springfield IL, Istanbul, Saint Petersburg, Ottawa, …"
    );
    assert_eq!(
        load.index.len(),
        lineage_core::gazetteer().len() + 21 - replaced
    );
}

#[test]
fn tree_places_still_come_first() {
    let e = enabled(&[US]);
    let mut cache = GazetteerCache::new();
    let tree = vec![("Ottumwa, Iowa".to_owned(), 3)];
    let s = suggest_places_with("ottumwa", &tree, &cache.get(&e.manager).index, LIMIT);
    assert_eq!(
        texts(&s)[..2],
        [
            "Ottumwa, Iowa",
            "Ottumwa, Wapello County, Iowa, United States"
        ]
    );
    assert_eq!(s[0].source, PlaceSource::Tree { count: 3 });
    // A pack place equal to a tree place is dropped.
    let tree = vec![("ottumwa, wapello county, iowa, united states".to_owned(), 1)];
    let s = suggest_places_with("ottum", &tree, &cache.get(&e.manager).index, LIMIT);
    assert_eq!(s[0].source, PlaceSource::Tree { count: 1 });
    assert!(s.iter().all(|s| s.source != PlaceSource::Pack), "{s:?}");
}

#[test]
fn packs_load_lazily_and_only_once() {
    let mut e = env();
    let mut cache = GazetteerCache::new();
    assert_eq!(cache.load_count(), 0);
    assert!(cache.peek(&e.manager).is_none(), "nothing loaded up front");

    // Installed but not enabled: the base gazetteer, nothing read.
    let load = cache.get(&e.manager);
    assert_eq!(load.index.pack_len(), 0);
    assert_eq!(load.index.len(), lineage_core::gazetteer().len());
    assert_eq!(cache.load_count(), 0);

    e.manager.enable(US).unwrap();
    assert!(cache.peek(&e.manager).is_none(), "stale after enabling");
    assert_eq!(cache.load_count(), 0, "enabling alone reads nothing");
    assert_eq!(
        suggest(&mut cache, &e.manager, "ottumwa")[0].text,
        "Ottumwa, Wapello County, Iowa, United States"
    );
    assert_eq!(cache.load_count(), 1);
    for q in ["o", "ot", "ott", "eldon", "springfield"] {
        suggest(&mut cache, &e.manager, q);
    }
    assert_eq!(cache.load_count(), 1, "reused while nothing changes");
    assert!(cache.peek(&e.manager).is_some());

    // A re-scan that finds the same packs keeps the cache.
    e.manager.refresh().unwrap();
    suggest(&mut cache, &e.manager, "ottumwa");
    assert_eq!(cache.load_count(), 1);

    cache.invalidate();
    suggest(&mut cache, &e.manager, "ottumwa");
    assert_eq!(cache.load_count(), 2, "invalidate forces a reload");
}

#[test]
fn enabling_disabling_updating_and_removing_invalidate_the_cache() {
    let mut e = env();
    let mut cache = GazetteerCache::new();
    assert!(suggest(&mut cache, &e.manager, "leningrad").is_empty());

    e.manager.enable(HISTORICAL).unwrap();
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "leningrad")),
        ["Saint Petersburg, Russia"]
    );

    e.manager.disable(HISTORICAL);
    assert!(suggest(&mut cache, &e.manager, "leningrad").is_empty());
    // Base places are back to base sources.
    let s = suggest(&mut cache, &e.manager, "saint petersburg");
    assert_eq!(s[0].source, PlaceSource::Gazetteer);

    e.manager.enable(HISTORICAL).unwrap();
    assert_eq!(suggest(&mut cache, &e.manager, "leningrad").len(), 1);

    // Updating the pack replaces its places (it stays enabled).
    let v2 = write_pack(
        &e.src,
        HISTORICAL,
        "1.1.0",
        &json!({
            "gazetteer_format": 1,
            "entries": [{"name": "Volgograd", "country": "Russia", "aliases": ["Stalingrad", "Tsaritsyn"]}]
        }),
    );
    let report = e.manager.install_from_dir(&v2).unwrap();
    assert_eq!(report.replaced_version.as_deref(), Some("1.0.0"));
    assert!(e.manager.is_active(HISTORICAL));
    assert!(suggest(&mut cache, &e.manager, "leningrad").is_empty());
    let s = suggest(&mut cache, &e.manager, "stalingrad");
    assert_eq!(texts(&s), ["Volgograd, Russia"]);
    assert_eq!(s[0].matched_alias.as_deref(), Some("Stalingrad"));
    assert_eq!(
        cache.get(&e.manager).info(HISTORICAL).unwrap().version,
        "1.1.0"
    );

    // Removing it falls back to the base gazetteer.
    e.manager.remove(HISTORICAL).unwrap();
    assert!(suggest(&mut cache, &e.manager, "stalingrad").is_empty());
    assert_eq!(cache.get(&e.manager).index.pack_len(), 0);
}

#[test]
fn broken_packs_fall_back_to_the_base_gazetteer() {
    let mut e = enabled(&[US, HISTORICAL]);
    let mut cache = GazetteerCache::new();
    assert_eq!(suggest(&mut cache, &e.manager, "reval").len(), 1);

    // Damage the installed copy behind the manager's back: the next load
    // (the folder changed, so it is forced here) re-verifies the file and
    // leaves that pack out, keeping the other one.
    let installed = e.manager.store().pack_dir(HISTORICAL).unwrap();
    fs::write(
        installed.join("places.json"),
        r#"{"gazetteer_format": 1, "entries": [{"name": "Evil"}]}"#,
    )
    .unwrap();
    cache.invalidate();
    let load = cache.get(&e.manager);
    assert!(
        matches!(load.error(HISTORICAL), Some(GazetteerError::Pack(_))),
        "{:?}",
        load.errors
    );
    assert_eq!(load.errors[0].name, "Historical Place Names (sample)");
    assert!(load.error(US).is_none());
    assert!(suggest(&mut cache, &e.manager, "reval").is_empty());
    assert!(!texts(&suggest(&mut cache, &e.manager, "evil")).contains(&"Evil"));
    assert_eq!(
        suggest(&mut cache, &e.manager, "ottumwa")[0].source,
        PlaceSource::Pack
    );

    // A re-scan finds the damage: the pack is inactive, nothing to report.
    e.manager.refresh().unwrap();
    assert!(!e.manager.is_active(HISTORICAL));
    let load = cache.get(&e.manager);
    assert!(load.errors.is_empty());
    assert_eq!(load.packs.len(), 1);

    // Valid pack, invalid gazetteer data: refused, base gazetteer kept.
    for (id, data) in [
        ("bad-format", json!({"gazetteer_format": 9, "entries": []})),
        ("not-places", json!({"places": ["Kent"]})),
        (
            "bad-coords",
            json!({"gazetteer_format": 1, "entries": [{"name": "Nowhere", "lat": 100.0, "lon": 0.0}]}),
        ),
    ] {
        let src = write_pack(&e.src, id, "1.0.0", &data);
        e.manager.install_from_dir(&src).unwrap();
        e.manager.enable(id).unwrap();
    }
    let load = cache.get(&e.manager);
    assert!(matches!(
        load.error("bad-format"),
        Some(GazetteerError::UnsupportedFormat { found: 9, .. })
    ));
    assert!(matches!(
        load.error("not-places"),
        Some(GazetteerError::Parse { .. })
    ));
    assert!(matches!(
        load.error("bad-coords"),
        Some(GazetteerError::InvalidEntry { .. })
    ));
    assert!(suggest(&mut cache, &e.manager, "nowhere").is_empty());
    assert_eq!(
        suggest(&mut cache, &e.manager, "ottumwa")[0].source,
        PlaceSource::Pack
    );
    // The base gazetteer still works.
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "chicago, il"))[0],
        "Chicago, Cook County, Illinois, United States"
    );
}

#[test]
fn only_gazetteer_packs_feed_place_suggestions() {
    let e = env();
    let data =
        json!({"gazetteer_format": 1, "entries": [{"name": "Quixotown", "country": "Spain"}]});
    let src = write_pack(&e.src, "names", "1.0.0", &data);
    // Same data but declared as another category.
    let manifest_path = src.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["category"] = json!("name-dictionaries");
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let mut m = e.manager;
    m.install_from_dir(&src).unwrap();
    m.enable("names").unwrap();
    let mut cache = GazetteerCache::new();
    assert!(suggest(&mut cache, &m, "quixotown").is_empty());
    assert_eq!(cache.load_count(), 0);
}

#[test]
fn a_large_pack_is_indexed_and_queried_quickly() {
    // 20 000 synthetic places: building and querying must stay well within
    // interactive budgets even in debug builds.
    let records: Vec<PlaceRecord> = (0..20_000)
        .map(|i| PlaceRecord {
            text: format!(
                "{}ton{i}, County{} County, State{}, Testland",
                ["Ash", "Brook", "Clay", "Dun", "Elm", "Fair", "Glen", "Hart"][i % 8],
                i % 300,
                i % 50
            ),
            aliases: vec![format!("Old Place{i}")],
            pack: None,
        })
        .collect();
    let index = PlaceIndex::with_base(records);
    assert_eq!(
        index.len(),
        20_000 + lineage_core::gazetteer().len(),
        "all indexed"
    );
    let start = std::time::Instant::now();
    for q in [
        "elmton12340",
        "elm",
        "old place19999",
        "county7 county, state7",
        "chicago",
        "emlton12340",
    ] {
        let s = suggest_places_with(q, &[], &index, LIMIT);
        assert!(!s.is_empty(), "{q}");
    }
    assert_eq!(
        suggest_places_with("elmton12340", &[], &index, LIMIT)[0].text,
        "Elmton12340, County40 County, State40, Testland"
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(20),
        "queries took {:?}",
        start.elapsed()
    );
}

#[test]
fn places_written_in_jurisdictions_need_every_part() {
    let one = |entry: Value| {
        GazetteerPackData::from_json(
            "p.json",
            &serde_json::to_vec(&json!({"gazetteer_format": 1, "entries": [entry]})).unwrap(),
        )
    };
    for entry in [
        json!({"name": "A", "display": ",,"}),
        json!({"name": "A", "display": " , "}),
        json!({"name": "A", "display": "A,,B"}),
        json!({"name": "A", "display": "A, B,"}),
        json!({"name": "A", "display": ",A"}),
        json!({"name": "A", "aliases": ["Town,, Country"]}),
        json!({"name": "A", "aliases": ["Town, "]}),
        json!({"name": "A", "aliases": [", Country"]}),
        json!({"name": "A", "aliases": [","]}),
    ] {
        let err = one(entry.clone()).unwrap_err();
        assert!(
            matches!(&err, GazetteerError::InvalidEntry { reason, .. } if reason.contains("empty part")),
            "{entry}: {err}"
        );
    }
    // Complete places, and commas in free text, are fine.
    for entry in [
        json!({"name": "A", "display": "A, B, C"}),
        json!({"name": "A", "aliases": ["Town, Country", "Old A"]}),
        json!({"name": "A", "note": "Renamed, 1930", "kind": "city, former"}),
    ] {
        assert!(one(entry.clone()).is_ok(), "{entry}");
    }

    // Such a pack is left out; the base gazetteer stays.
    let mut e = env();
    let src = write_pack(
        &e.src,
        "empty-parts",
        "1.0.0",
        &json!({"gazetteer_format": 1, "entries": [
            {"name": "Okplace", "country": "Testland"},
            {"name": "Badplace", "display": ",,"}
        ]}),
    );
    e.manager.install_from_dir(&src).unwrap();
    e.manager.enable("empty-parts").unwrap();
    let mut cache = GazetteerCache::new();
    let load = cache.get(&e.manager);
    assert!(matches!(
        load.error("empty-parts"),
        Some(GazetteerError::InvalidEntry { index: 2, .. })
    ));
    assert_eq!(load.index.pack_len(), 0, "the whole pack is left out");
    assert!(suggest(&mut cache, &e.manager, "okplace").is_empty());
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "chicago, il"))[0],
        "Chicago, Cook County, Illinois, United States"
    );
}

#[test]
fn a_repaired_pack_loads_again_after_refresh_and_invalidate() {
    let mut e = enabled(&[HISTORICAL]);
    let mut cache = GazetteerCache::new();
    let file = e
        .manager
        .store()
        .pack_dir(HISTORICAL)
        .unwrap()
        .join("places.json");
    let good = fs::read(&file).unwrap();
    // Damaged before the first load: the read fails its checksum.
    fs::write(&file, b"{}").unwrap();
    let load = cache.get(&e.manager);
    assert!(matches!(
        load.error(HISTORICAL),
        Some(GazetteerError::Pack(_))
    ));
    assert!(!texts(&suggest(&mut cache, &e.manager, "reval")).contains(&"Tallinn, Estonia"));

    // Repaired: the manifest is unchanged, so the signature is too; the
    // re-scan plus invalidate retries the read.
    fs::write(&file, &good).unwrap();
    e.manager.refresh().unwrap();
    assert!(e.manager.is_active(HISTORICAL));
    cache.invalidate();
    let load = cache.get(&e.manager);
    assert!(load.errors.is_empty(), "{:?}", load.errors);
    assert_eq!(
        texts(&suggest(&mut cache, &e.manager, "reval"))[0],
        "Tallinn, Estonia"
    );
}

#[test]
fn metadata_only_updates_reload_the_pack() {
    let mut e = enabled(&[US]);
    let mut cache = GazetteerCache::new();
    let before = cache.get(&e.manager);
    assert_eq!(before.info(US).unwrap().license, "CC0-1.0");
    let loads = cache.load_count();

    // Same version and data files; only name, attribution and license change.
    let src = copy_fixture(&e.src.join("meta"), US);
    let path = src.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["name"] = json!("US Places (renamed)");
    manifest["attribution"] = json!("New credit line");
    manifest["license"] = json!("CC-BY-4.0");
    fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    let report = e.manager.install_from_dir(&src).unwrap();
    assert_eq!(report.replaced_version.as_deref(), Some("1.0.0"));

    let after = cache.get(&e.manager);
    assert_eq!(cache.load_count(), loads + 1, "metadata change reloads");
    let info = after.info(US).unwrap();
    assert_eq!(info.name, "US Places (renamed)");
    assert_eq!(info.attribution.as_deref(), Some("New credit line"));
    assert_eq!(info.license, "CC-BY-4.0");
    let s = suggest(&mut cache, &e.manager, "ottumwa");
    assert_eq!(
        &*s[0].pack.as_ref().unwrap().pack_name,
        "US Places (renamed)"
    );
}

// ---------------------------------------------------------------------------
// The shipped Census packs in `packs/` (TASK-0125). They are generated by
// `scripts/build_us_gazetteer_packs.py`, are not compiled into the app, and
// are installed here exactly as a user would install them from the folder.

const COUNTIES: &str = "us-counties";
const PLACES: &str = "us-populated-places";
const COUNTY_COUNT: usize = 3_222;
const PLACE_COUNT: usize = 32_333;

fn shipped_pack(id: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs")
        .join(id)
}

/// A store with both shipped packs installed straight from `packs/`
/// (`PackStore::install_from_dir`, which checks every SHA-256) and enabled.
fn shipped_env() -> (tempfile::TempDir, PackManager) {
    let tmp = tempfile::tempdir().unwrap();
    let store = PackStore::new(tmp.path().join("store"));
    for id in [COUNTIES, PLACES] {
        let report = store.install_from_dir(&shipped_pack(id), APP).unwrap();
        assert_eq!(report.manifest.id, id);
        assert_eq!(report.manifest.category, PackCategory::Gazetteer);
    }
    let mut manager = PackManager::open(store, APP).unwrap();
    for id in [COUNTIES, PLACES] {
        assert!(manager.get(id).unwrap().status.is_usable());
        manager.enable(id).unwrap();
    }
    (tmp, manager)
}

#[test]
fn shipped_packs_match_their_manifests_and_validate() {
    for (id, file, count) in [
        (COUNTIES, "counties.json", COUNTY_COUNT),
        (PLACES, "places.json", PLACE_COUNT),
    ] {
        let dir = shipped_pack(id);
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["id"], id);
        assert_eq!(manifest["category"], "gazetteer");
        for f in manifest["files"].as_array().unwrap() {
            let bytes = fs::read(dir.join(f["path"].as_str().unwrap())).unwrap();
            assert!(!bytes.contains(&b'\r'), "{id}/{}: CR bytes", f["path"]);
            assert_eq!(f["size"].as_u64().unwrap(), bytes.len() as u64);
            assert_eq!(f["sha256"].as_str().unwrap(), sha256_hex(&bytes));
        }
        let bytes = fs::read(dir.join(file)).unwrap();
        // Compact enough to parse and index quickly, far under the 32 MiB
        // per-file pack limit.
        assert!(bytes.len() < 8 * 1024 * 1024, "{id}: {} bytes", bytes.len());
        let data = GazetteerPackData::from_json(file, &bytes).unwrap();
        assert_eq!(data.entries.len(), count, "{id}");
        assert_eq!(data.dataset.as_ref().unwrap().version, "2024");
        assert!(data.entries.iter().all(|e| e.coordinates().is_some()));
        // Every place keeps its own suggestion (the index drops repeats).
        let mut texts: Vec<String> = data
            .entries
            .iter()
            .map(|e| e.display_text().to_lowercase())
            .collect();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), count, "{id}: repeated place texts");
    }
}

#[test]
fn shipped_packs_load_and_answer_queries_quickly() {
    let (_tmp, manager) = shipped_env();
    let started = std::time::Instant::now();
    let load = lineage_core::load_gazetteer_packs(&manager);
    let indexed = started.elapsed();
    assert!(load.errors.is_empty(), "{:?}", load.errors);
    assert_eq!(load.info(COUNTIES).unwrap().entries, COUNTY_COUNT);
    assert_eq!(load.info(PLACES).unwrap().entries, PLACE_COUNT);
    let index = &load.index;
    // Pack places that equal a county (Carson City, independent cities) or
    // a base place collapse into one, so allow a few fewer than the sum.
    assert!(index.pack_len() > COUNTY_COUNT + PLACE_COUNT - 100);
    assert!(index.pack_len() <= COUNTY_COUNT + PLACE_COUNT);

    let queries: &[(&str, &str, &str)] = &[
        (
            "Autauga County, Alabama",
            "Autauga County, Alabama, United States",
            "county",
        ),
        (
            "Los Angeles County",
            "Los Angeles County, California, United States",
            "county",
        ),
        (
            "Orleans Parish",
            "Orleans Parish, Louisiana, United States",
            "parish",
        ),
        (
            "San Juan Municipio",
            "San Juan Municipio, Puerto Rico, United States",
            "municipio",
        ),
        (
            "San Juan, Puerto Rico",
            "San Juan, San Juan Municipio, Puerto Rico, United States",
            "zona urbana",
        ),
        (
            "Eldon, Missouri",
            "Eldon, Miller County, Missouri, United States",
            "city",
        ),
        (
            "Abanda",
            "Abanda, Chambers County, Alabama, United States",
            "census-designated place",
        ),
        (
            "Abbeville, SC",
            "Abbeville, Abbeville County, South Carolina, United States",
            "city",
        ),
        (
            "Alexandria, VA",
            "Alexandria, Virginia, United States",
            "independent city",
        ),
        (
            "Juneau City and Borough",
            "Juneau City and Borough, Alaska, United States",
            "city and borough",
        ),
        (
            "District of Columbia",
            "District of Columbia, United States",
            "federal district",
        ),
    ];
    let mut slowest = std::time::Duration::ZERO;
    for &(query, expected, kind) in queries {
        let started = std::time::Instant::now();
        let found = suggest_places_with(query, &[], index, LIMIT);
        slowest = slowest.max(started.elapsed());
        let hit = found
            .iter()
            .find(|s| s.text == expected)
            .unwrap_or_else(|| panic!("{query}: {:?}", texts(&found)));
        assert_eq!(hit.source, PlaceSource::Pack, "{query}");
        let pack = hit.pack.as_ref().unwrap();
        assert_eq!(pack.kind.as_deref(), Some(kind), "{query}");
        assert!(pack.coordinates.is_some(), "{query}");
    }

    // Coordinates are the Census internal points.
    let autauga = index
        .pack_place("Autauga County, Alabama, United States")
        .unwrap();
    let c = autauga.coordinates.unwrap();
    assert_eq!((c.lat, c.lon), (32.532237, -86.64644));
    assert_eq!(&*autauga.pack_id, COUNTIES);

    // Every Eldon, with its county and state, from one prefix.
    let eldons = suggest_places_with("Eldon", &[], index, LIMIT);
    for place in [
        "Wapello County, Iowa",
        "Miller County, Missouri",
        "Cherokee County, Oklahoma",
    ] {
        let text = format!("Eldon, {place}, United States");
        assert!(
            texts(&eldons).contains(&text.as_str()),
            "{:?}",
            texts(&eldons)
        );
    }
    // Aliases: the city name of a consolidated government, a former name.
    let nashville = suggest_places_with("Nashville, Tennessee", &[], index, LIMIT);
    let hit = nashville
        .iter()
        .find(|s| s.text == "Nashville-Davidson, Davidson County, Tennessee, United States")
        .unwrap_or_else(|| panic!("{:?}", texts(&nashville)));
    // Its county now sets it apart from the base gazetteer's "Nashville,
    // Davidson County"; the city name stays an alias.
    let pack = hit.pack.as_ref().unwrap();
    assert!(pack.aliases.iter().any(|a| a == "Nashville"), "{pack:?}");
    let ventura = suggest_places_with("Ventura", &[], index, LIMIT);
    assert!(
        texts(&ventura).contains(&"San Buenaventura, Ventura County, California, United States"),
        "{:?}",
        texts(&ventura)
    );
    // A typo still finds the place.
    let typo = suggest_places_with("Autagua County", &[], index, LIMIT);
    assert!(
        texts(&typo).contains(&"Autauga County, Alabama, United States"),
        "{:?}",
        texts(&typo)
    );

    // Generous bounds so slow, unoptimised CI runners pass. A release build
    // indexes both packs (plus the base gazetteer) in about 0.1 s and
    // answers each query in at most about 10 ms.
    eprintln!(
        "indexed {} places in {indexed:?}; slowest of {} queries {slowest:?}",
        index.len(),
        queries.len()
    );
    assert!(indexed.as_secs() < 30, "indexing took {indexed:?}");
    assert!(slowest.as_secs() < 2, "a query took {slowest:?}");
}

#[test]
fn shipped_packs_are_not_compiled_into_the_app() {
    // Without any pack the place index is the bundled base gazetteer only.
    let base = PlaceIndex::base();
    assert_eq!(base.pack_len(), 0);
    assert!(base.len() < 10_000, "{}", base.len());
    for (query, text) in [
        ("Abanda", "Abanda, Chambers County, Alabama, United States"),
        ("Autauga County", "Autauga County, Alabama, United States"),
    ] {
        let found = suggest_places(query, &[], LIMIT);
        assert!(!texts(&found).contains(&text), "{:?}", texts(&found));
    }
}

/// The Census places pack names Tyler's county, as the base gazetteer's
/// "Tyler, Smith County, Texas, United States" does, so Tyler is listed
/// once, with the pack's details.
#[test]
fn shipped_county_places_do_not_repeat_base_places() {
    let (_tmp, manager) = shipped_env();
    let load = lineage_core::load_gazetteer_packs(&manager);
    let index = &load.index;
    let tylers: Vec<String> = suggest_places_with("Tyler", &[], index, 20)
        .into_iter()
        .map(|s| s.text)
        .filter(|t| t.starts_with("Tyler, ") && t.contains("Texas"))
        .collect();
    assert_eq!(tylers, ["Tyler, Smith County, Texas, United States"]);
    let pack = index
        .pack_place("Tyler, Smith County, Texas, United States")
        .expect("pack details kept");
    assert_eq!(&*pack.pack_id, PLACES);
    assert_eq!(pack.kind.as_deref(), Some("city"));
    assert!(pack.coordinates.is_some());
}

/// A place lying in one county carries it (2020 Census Place-by-County), so
/// same-named places read apart; one spanning several counties, or its own
/// county equivalent, keeps the three-part name.
#[test]
fn shipped_places_carry_their_exact_county() {
    let (_tmp, manager) = shipped_env();
    let load = lineage_core::load_gazetteer_packs(&manager);
    let index = &load.index;
    let crocketts: Vec<String> = suggest_places_with("Crockett", &[], index, LIMIT)
        .into_iter()
        .map(|s| s.text)
        .filter(|t| t.starts_with("Crockett, "))
        .collect();
    for (text, kind) in [
        ("Crockett, Houston County, Texas, United States", "city"),
        (
            "Crockett, Contra Costa County, California, United States",
            "census-designated place",
        ),
    ] {
        assert_eq!(
            crocketts.iter().filter(|t| *t == text).count(),
            1,
            "{text} once: {crocketts:?}"
        );
        let pack = index.pack_place(text).expect(text);
        assert_eq!(&*pack.pack_id, PLACES, "{text}");
        assert_eq!(pack.kind.as_deref(), Some(kind), "{text}");
    }
    // No county-less duplicate of a county-qualified Crockett.
    for text in [
        "Crockett, Texas, United States",
        "Crockett, California, United States",
    ] {
        assert!(!crocketts.iter().any(|t| t == text), "{crocketts:?}");
    }
    // Alexandria, Virginia is an independent city, its own county equivalent.
    assert!(index
        .pack_place("Alexandria, Virginia, United States")
        .is_some());

    // The packaged places file: every county is a single clean level, and
    // most places carry one.
    let bytes = fs::read(shipped_pack(PLACES).join("places.json")).unwrap();
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    let entries = data["entries"].as_array().unwrap();
    let place = |name: &str, state: &str| {
        entries
            .iter()
            .find(|e| e["name"] == name && e["admin1"] == state)
            .unwrap_or_else(|| panic!("{name}, {state}"))
    };
    assert_eq!(place("Crockett", "Texas")["admin2"], "Houston County");
    assert_eq!(
        place("Crockett", "California")["admin2"],
        "Contra Costa County"
    );
    // San Antonio spans Bexar, Comal and Medina counties: no single county.
    assert!(place("San Antonio", "Texas").get("admin2").is_none());
    // Connecticut places keep their historical county.
    assert_eq!(
        place("Ansonia", "Connecticut")["admin2"],
        "New Haven County"
    );
    let with_county = entries.iter().filter(|e| e.get("admin2").is_some()).count();
    assert!(with_county > 30_000, "{with_county}");
    assert!(with_county < entries.len() - 1_000, "{with_county}");
    for e in entries {
        if let Some(c) = e.get("admin2") {
            let c = c.as_str().unwrap();
            assert!(!c.is_empty() && !c.contains(','), "{e}");
            assert_ne!(Some(c), e["name"].as_str(), "{e}");
            assert_ne!(Some(c), e["admin1"].as_str(), "{e}");
        }
    }
}
