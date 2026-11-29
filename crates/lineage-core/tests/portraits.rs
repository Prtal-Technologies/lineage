use std::fs;
use std::path::Path;

use image::{Rgb, RgbImage};
use lineage_core::portraits::{PortraitStore, MAX_PORTRAIT_EDGE};
use lineage_core::privacy::{export_private, sanitize, PrivacyMode, PrivacyOptions, PrivateFormat};
use lineage_core::{
    backup_path, load, save, ExportFormat, GedcomVersion, MergePlan, PersonData, PersonId,
    TreeDocument,
};

fn portrait(doc: &TreeDocument, id: PersonId) -> &str {
    doc.person(id).unwrap().portrait.as_deref().unwrap()
}

fn image(path: &Path, color: [u8; 3]) {
    RgbImage::from_pixel(640, 320, Rgb(color))
        .save(path)
        .unwrap();
}

#[test]
fn portraitless_files_save_byte_identically_without_a_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("legacy.lineage");
    // Existing v2 fixture, including unknown fields which must also survive.
    let fixture = include_str!("fixtures/schemas/v2_with_unknown_fields.lineage");
    fs::write(&old, fixture).unwrap();
    assert!(!fixture.contains("\"portrait\""));
    let mut legacy = load(&old).unwrap();
    assert!(legacy.people().all(|p| p.portrait.is_none()));
    let new = dir.path().join("copy.lineage");
    PortraitStore::new(Some(&old))
        .save(&mut legacy, &new)
        .unwrap();
    assert_eq!(fs::read(&new).unwrap(), fixture.as_bytes());
    assert!(!dir.path().join("copy.portraits").exists());
}

#[test]
fn legacy_non_string_portraits_including_null_round_trip_as_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Legacy.lineage");
    let mut tree = TreeDocument::new();
    let id = tree.add_person(PersonData::named("A")).unwrap();
    let baseline = lineage_core::file::to_json(&tree);
    for value in ["null", "true", "42", "[]", "{}"] {
        let input = baseline.replace(
            "\"notes\": \"\"",
            &format!("\"notes\": \"\",\n      \"portrait\": {value}"),
        );
        fs::write(&path, format!("{input}\n")).unwrap();
        let mut doc = load(&path).unwrap();
        let person = doc.person(id).unwrap();
        assert!(person.portrait.is_none());
        assert_eq!(
            person.extensions()["portrait"],
            serde_json::from_str::<serde_json::Value>(value).unwrap()
        );
        let old = fs::read(&path).unwrap();
        PortraitStore::new(Some(&path))
            .save(&mut doc, &path)
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), old);
        doc.set_portrait(id, Some("Legacy.portraits/new.png".into()))
            .unwrap();
        assert!(!doc
            .person(id)
            .unwrap()
            .extensions()
            .contains_key("portrait"));
        assert_eq!(
            lineage_core::file::from_json(&lineage_core::file::to_json(&doc)).unwrap(),
            doc
        );
    }
}

#[test]
fn jpeg_is_staged_and_reencoded_as_a_bounded_png() {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("original.jpg");
    image(&photo, [70, 140, 210]);
    let mut tree = TreeDocument::new();
    let person = tree.add_person(PersonData::named("A")).unwrap();
    let mut assets = PortraitStore::default();
    assets.attach(&mut tree, person, &photo).unwrap();
    fs::remove_file(photo).unwrap();
    let reference = portrait(&tree, person).to_owned();
    let thumb = assets.thumbnail(&reference).unwrap();
    assert_eq!(
        thumb.dimensions(),
        (MAX_PORTRAIT_EDGE, MAX_PORTRAIT_EDGE / 2)
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    let path = dir.path().join("Family.lineage");
    let (_, remap) = assets.save(&mut tree, &path).unwrap();
    let saved = portrait(&tree, person);
    assert_eq!(remap[&reference], saved);
    assert!(saved.starts_with("Family.portraits/"));
    assert!(saved.ends_with(".png"));
    let bytes = fs::read(dir.path().join(saved)).unwrap();
    assert_eq!(
        image::guess_format(&bytes).unwrap(),
        image::ImageFormat::Png
    );
    assert_eq!(load(&path).unwrap(), tree);
    assert_eq!(
        PortraitStore::new(Some(&path)).thumbnail(saved).unwrap(),
        thumb
    );
}

#[test]
fn save_as_copies_only_current_assets_and_backup_keeps_previous_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("original.png");
    let path = dir.path().join("Family.lineage");
    let mut doc = TreeDocument::new();
    let person = doc.add_person(PersonData::named("A")).unwrap();
    let mut store = PortraitStore::default();
    image(&photo, [225, 20, 30]);
    store.attach(&mut doc, person, &photo).unwrap();
    store.save(&mut doc, &path).unwrap();
    let old = portrait(&doc, person).to_owned();
    image(&photo, [20, 40, 60]);
    store.attach(&mut doc, person, &photo).unwrap();
    store.save(&mut doc, &path).unwrap();
    let current = portrait(&doc, person).to_owned();
    assert_ne!(old, current);
    let backup = load(&backup_path(&path)).unwrap();
    assert_eq!(portrait(&backup, person), old);
    assert_eq!(
        store.thumbnail(&old).unwrap().get_pixel(0, 0).0,
        [225, 20, 30, 255]
    );

    let new_dir = dir.path().join("moved");
    fs::create_dir(&new_dir).unwrap();
    let new = new_dir.join("Renamed.lineage");
    store.save(&mut doc, &new).unwrap();
    assert_eq!(
        fs::read_dir(new_dir.join("Renamed.portraits"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(portrait(&load(&path).unwrap(), person), current);
    assert_eq!(load(&new).unwrap(), doc);
    let new_portrait = portrait(&doc, person);
    assert_eq!(
        fs::read(new_dir.join(new_portrait)).unwrap(),
        fs::read(dir.path().join(current)).unwrap()
    );
    assert_eq!(
        PortraitStore::new(Some(&new))
            .thumbnail(new_portrait)
            .unwrap()
            .get_pixel(0, 0)
            .0,
        [20, 40, 60, 255]
    );
}

#[test]
fn broken_and_unsafe_references_are_inert_and_survive_open() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("Family.lineage");
    let mut doc = TreeDocument::new();
    let mut ids = Vec::new();
    for reference in [
        "Family.portraits/missing.png",
        "Family.portraits/broken.png",
        "Family.portraits/../escape.png",
        "absolute.png",
    ] {
        let person = doc.add_person(PersonData::named("A")).unwrap();
        doc.set_portrait(person, Some(reference.into())).unwrap();
        ids.push(person);
    }
    fs::create_dir(dir.path().join("Family.portraits")).unwrap();
    fs::write(dir.path().join("Family.portraits/broken.png"), b"not a PNG").unwrap();
    image(&dir.path().join("escape.png"), [1, 2, 3]);
    save(&doc, &from).unwrap();
    let mut doc = load(&from).unwrap();
    let mut store = PortraitStore::new(Some(&from));
    for &id in &ids {
        assert!(store.thumbnail(portrait(&doc, id)).is_none());
    }
    let to = dir.path().join("Copy.lineage");
    store.save(&mut doc, &to).unwrap();
    assert!(!dir.path().join("Copy.portraits").exists());
    assert_eq!(
        portrait(&load(&to).unwrap(), ids[1]),
        "Copy.portraits/broken.png"
    );
    assert_eq!(portrait(&doc, ids[2]), "Family.portraits/../escape.png");
}

#[test]
fn failed_asset_save_preserves_the_tree_backup_and_staged_image() {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.png");
    image(&photo, [4, 5, 6]);
    let path = dir.path().join("Family.lineage");
    let mut doc = TreeDocument::new();
    let id = doc.add_person(PersonData::named("Original")).unwrap();
    save(&doc, &path).unwrap();
    doc.person_data_mut(id).unwrap().name = "Current".into();
    save(&doc, &path).unwrap();
    let original_backup = fs::read(backup_path(&path)).unwrap();
    let original_tree = fs::read(&path).unwrap();
    let blocked = dir.path().join("Family.portraits");
    fs::write(&blocked, b"not a directory").unwrap();
    let mut store = PortraitStore::new(Some(&path));
    store.attach(&mut doc, id, &photo).unwrap();
    let staged = portrait(&doc, id).to_owned();
    assert!(store.save(&mut doc, &path).is_err());
    assert_eq!(fs::read(&path).unwrap(), original_tree);
    assert_eq!(fs::read(backup_path(&path)).unwrap(), original_backup);
    assert_eq!(portrait(&doc, id), staged);
    assert!(store.thumbnail(&staged).is_some());
    fs::remove_file(blocked).unwrap();
    store.save(&mut doc, &path).unwrap();
    assert_eq!(load(&path).unwrap(), doc);
}

#[cfg(unix)]
#[test]
fn a_symlinked_sidecar_is_never_read_or_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Family.lineage");
    let outside = dir.path().join("other");
    fs::create_dir(&outside).unwrap();
    let photo = outside.join("photo.png");
    RgbImage::from_pixel(32, 32, Rgb([4, 5, 6]))
        .save(&photo)
        .unwrap();
    std::os::unix::fs::symlink(&outside, dir.path().join("Family.portraits")).unwrap();
    let mut doc = TreeDocument::new();
    let id = doc.add_person(PersonData::named("A")).unwrap();
    doc.set_portrait(id, Some("Family.portraits/photo.png".into()))
        .unwrap();
    let mut store = PortraitStore::new(Some(&path));
    assert!(store.thumbnail(portrait(&doc, id)).is_none());
    store.attach(&mut doc, id, &photo).unwrap();
    assert!(store.save(&mut doc, &path).is_err());
    assert!(!path.exists());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
}

#[test]
fn privacy_strips_hidden_references_and_exports_never_include_portraits() {
    let mut doc = TreeDocument::new();
    let living = doc.add_person(PersonData::named("A")).unwrap();
    let dead = doc
        .add_person(PersonData {
            death: "1920".into(),
            ..PersonData::named("B")
        })
        .unwrap();
    for (id, name) in [(living, "living"), (dead, "dead")] {
        doc.set_portrait(id, Some(format!("Family.portraits/{name}.png")))
            .unwrap();
    }
    for mode in [
        PrivacyMode::RedactLiving,
        PrivacyMode::ExcludeLiving,
        PrivacyMode::AnonymizeAll,
    ] {
        let opts = PrivacyOptions::new(mode);
        let copy = sanitize(&doc, &opts).document;
        match mode {
            PrivacyMode::ExcludeLiving => assert!(!copy.contains(living)),
            _ => assert!(copy.person(living).unwrap().portrait.is_none()),
        }
        assert_eq!(
            copy.person(dead).unwrap().portrait.is_none(),
            mode == PrivacyMode::AnonymizeAll
        );
        let mut without_assets = doc.clone();
        without_assets.set_portrait(living, None).unwrap();
        without_assets.set_portrait(dead, None).unwrap();
        for format in [
            PrivateFormat::Gedcom(GedcomVersion::V551),
            PrivateFormat::Image(ExportFormat::Svg),
        ] {
            let attached = export_private(&doc, &opts, format, Default::default()).unwrap();
            let no_portraits =
                export_private(&without_assets, &opts, format, Default::default()).unwrap();
            assert_eq!(attached, no_portraits);
        }
    }
    assert!(doc.person(living).unwrap().portrait.is_some());
}

#[test]
fn merge_uses_absorbed_portrait_only_if_keep_has_none() {
    let mut doc = TreeDocument::new();
    let keep = doc.add_person(PersonData::named("A")).unwrap();
    let absorb = doc.add_person(PersonData::named("B")).unwrap();
    let source = "Family.portraits/source.png";
    doc.set_portrait(absorb, Some(source.into())).unwrap();
    let plan = MergePlan::new(&doc, keep, absorb).unwrap();
    let mut without = doc.clone();
    without.merge_people(&plan).unwrap();
    assert_eq!(portrait(&without, keep), source);
    let target = "Family.portraits/target.png";
    doc.set_portrait(keep, Some(target.into())).unwrap();
    doc.merge_people(&plan).unwrap();
    assert_eq!(portrait(&doc, keep), target);
}
