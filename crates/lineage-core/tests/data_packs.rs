//! Data-pack manager: manifest validation, compatibility, dependency and
//! conflict resolution, integrity, path / size / executable rejection and
//! the install → update → remove lifecycle.

use std::fs;
use std::path::{Path, PathBuf};

use lineage_core::packs::{verify_dir, MANIFEST_FILE};
use lineage_core::{
    sha256_hex, PackCategory, PackError, PackIssue, PackLimits, PackManager, PackManifest,
    PackStatus, PackStore, PACK_FORMAT_VERSION,
};
use serde_json::{json, Value};

const APP: &str = "0.4.3-alpha";

/// A pack folder under construction.
struct Fixture {
    manifest: Value,
    files: Vec<(String, Vec<u8>)>,
}

fn pack(id: &str, version: &str) -> Fixture {
    Fixture {
        manifest: json!({
            "pack_format_version": PACK_FORMAT_VERSION,
            "id": id,
            "name": format!("Pack {id}"),
            "version": version,
            "category": "gazetteer",
            "description": "Test data",
            "author": "Lineage tests",
            "license": "CC0-1.0",
            "attribution": "Made up for tests",
        }),
        files: vec![(
            "places.json".to_owned(),
            format!("{{\"id\":\"{id}\",\"version\":\"{version}\"}}").into_bytes(),
        )],
    }
}

impl Fixture {
    fn set(mut self, key: &str, value: Value) -> Self {
        self.manifest[key] = value;
        self
    }

    fn file(mut self, path: &str, bytes: &[u8]) -> Self {
        self.files.push((path.to_owned(), bytes.to_vec()));
        self
    }

    fn dep(mut self, id: &str, min: Option<&str>) -> Self {
        let deps = self.manifest["dependencies"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut deps = deps;
        deps.push(match min {
            Some(v) => json!({"id": id, "min_version": v}),
            None => json!({"id": id}),
        });
        self.manifest["dependencies"] = Value::Array(deps);
        self
    }

    fn conflicts(self, ids: &[&str]) -> Self {
        self.set("conflicts", json!(ids))
    }

    /// The manifest with `files` filled in from the actual bytes.
    fn manifest_json(&self) -> Value {
        let mut m = self.manifest.clone();
        if m.get("files").is_none() {
            m["files"] = self
                .files
                .iter()
                .map(|(p, b)| json!({"path": p, "sha256": sha256_hex(b), "size": b.len()}))
                .collect();
        }
        m
    }

    fn write_to(&self, dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        for (p, bytes) in &self.files {
            let path = dir.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fs::write(
            dir.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&self.manifest_json()).unwrap(),
        )
        .unwrap();
        dir.to_path_buf()
    }

    /// Writes the pack to a fresh folder in `tmp`.
    fn write(&self, tmp: &Path) -> PathBuf {
        let id = self.manifest["id"].as_str().unwrap_or("pack");
        let v = self.manifest["version"].as_str().unwrap_or("x");
        let mut dir = tmp.join(format!("src-{id}-{v}"));
        let mut n = 0;
        while dir.exists() {
            n += 1;
            dir = tmp.join(format!("src-{id}-{v}-{n}"));
        }
        self.write_to(&dir)
    }

    fn validate(&self) -> Result<PackManifest, PackError> {
        PackManifest::from_json(
            &serde_json::to_vec(&self.manifest_json()).unwrap(),
            &PackLimits::default(),
        )
    }
}

fn store(tmp: &Path) -> PackStore {
    PackStore::new(tmp.join("store"))
}

// ----- manifest validation -------------------------------------------------

#[test]
fn a_complete_manifest_validates_and_round_trips() {
    let f = pack("uk-places", "1.2.0")
        .set("min_app_version", json!("0.4.0"))
        .dep("base-places", Some("1.0.0"))
        .conflicts(&["old-uk-places"]);
    let m = f.validate().unwrap();
    assert_eq!(m.id, "uk-places");
    assert_eq!(m.category, PackCategory::Gazetteer);
    assert_eq!(m.parsed_version().unwrap().to_string(), "1.2.0");
    assert_eq!(m.dependencies[0].min_version.as_deref(), Some("1.0.0"));
    assert_eq!(m.total_size(), f.files[0].1.len() as u64);
    let again = PackManifest::from_json(m.to_json().as_bytes(), &PackLimits::default()).unwrap();
    assert_eq!(again, m);
    // Every category is accepted.
    for c in PackCategory::ALL {
        pack("x", "1.0.0")
            .set("category", json!(c.id()))
            .validate()
            .unwrap();
    }
}

#[test]
fn invalid_manifests_are_rejected_with_a_reason() {
    let field = |r: Result<PackManifest, PackError>| match r {
        Err(PackError::InvalidField { field, .. }) => field,
        other => panic!("expected InvalidField, got {other:?}"),
    };
    assert!(matches!(
        pack("Bad Id", "1.0.0").validate(),
        Err(PackError::InvalidId(_))
    ));
    assert!(matches!(
        pack("x", "1.0").validate(),
        Err(PackError::InvalidVersion {
            field: "version",
            ..
        })
    ));
    assert!(matches!(
        pack("x", "1.0.0")
            .set("min_app_version", json!("soon"))
            .validate(),
        Err(PackError::InvalidVersion {
            field: "min_app_version",
            ..
        })
    ));
    assert_eq!(
        field(pack("x", "1.0.0").set("license", json!(" ")).validate()),
        "license"
    );
    assert_eq!(
        field(pack("x", "1.0.0").set("author", json!("")).validate()),
        "author"
    );
    assert_eq!(
        field(pack("x", "1.0.0").set("name", json!("")).validate()),
        "name"
    );
    assert_eq!(
        field(pack("x", "1.0.0").set("name", json!("a\u{7}b")).validate()),
        "name"
    );
    assert_eq!(
        field(pack("x", "1.0.0").dep("x", None).validate()),
        "dependencies"
    );
    assert_eq!(
        field(pack("x", "1.0.0").dep("y", None).dep("y", None).validate()),
        "dependencies"
    );
    assert_eq!(
        field(pack("x", "1.0.0").conflicts(&["x"]).validate()),
        "conflicts"
    );
    assert_eq!(
        field(
            pack("x", "1.0.0")
                .dep("y", None)
                .conflicts(&["y"])
                .validate()
        ),
        "conflicts"
    );
    assert_eq!(
        field(pack("x", "1.0.0").conflicts(&["Y!"]).validate()),
        "conflicts"
    );
    assert!(matches!(
        pack("x", "1.0.0").dep("y", Some("one")).validate(),
        Err(PackError::InvalidVersion { .. })
    ));
    assert_eq!(
        field(pack("x", "1.0.0").set("files", json!([])).validate()),
        "files"
    );
    assert_eq!(
        field(
            pack("x", "1.0.0")
                .set(
                    "files",
                    json!([{"path": "a.json", "sha256": "ABC", "size": 2}])
                )
                .validate()
        ),
        "files.sha256"
    );
    // Required fields and unknown fields are schema errors.
    let mut f = pack("x", "1.0.0");
    f.manifest.as_object_mut().unwrap().remove("license");
    assert!(matches!(f.validate(), Err(PackError::ManifestParse(_))));
    assert!(matches!(
        pack("x", "1.0.0")
            .set("run", json!("install.sh"))
            .validate(),
        Err(PackError::ManifestParse(_))
    ));
    assert!(matches!(
        pack("x", "1.0.0")
            .set("category", json!("plugins"))
            .validate(),
        Err(PackError::ManifestParse(_))
    ));
    assert!(matches!(
        PackManifest::from_json(b"not json", &PackLimits::default()),
        Err(PackError::ManifestParse(_))
    ));
    // Case-insensitive duplicates and file/folder clashes.
    let digest = sha256_hex(b"{}");
    let files = |paths: &[&str]| {
        Value::Array(
            paths
                .iter()
                .map(|p| json!({"path": p, "sha256": digest, "size": 2}))
                .collect(),
        )
    };
    assert!(matches!(
        pack("x", "1.0.0")
            .set("files", files(&["A.json", "a.JSON"]))
            .validate(),
        Err(PackError::DuplicatePath(_))
    ));
    assert!(matches!(
        pack("x", "1.0.0")
            .set("files", files(&["a.json", "a.json/b.json"]))
            .validate(),
        Err(PackError::InvalidPath { .. })
    ));
}

#[test]
fn compatibility_checks_format_and_app_version() {
    // A newer format is reported as such, even with fields this build
    // does not know.
    let future = pack("x", "1.0.0")
        .set("pack_format_version", json!(PACK_FORMAT_VERSION + 1))
        .set("scripts", json!(["new-feature"]));
    assert_eq!(
        future.validate(),
        Err(PackError::UnsupportedFormat {
            found: PACK_FORMAT_VERSION + 1,
            supported: PACK_FORMAT_VERSION
        })
    );
    assert!(matches!(
        pack("x", "1.0.0")
            .set("pack_format_version", json!(0))
            .validate(),
        Err(PackError::UnsupportedFormat { found: 0, .. })
    ));

    let needs = |v: &str| {
        pack("x", "1.0.0")
            .set("min_app_version", json!(v))
            .validate()
            .unwrap()
    };
    assert_eq!(needs("0.4.0").check_compatibility(APP), Ok(()));
    assert_eq!(needs("0.4.3-alpha").check_compatibility(APP), Ok(()));
    assert!(
        matches!(
            needs("0.4.3").check_compatibility(APP),
            Err(PackError::AppTooOld { .. })
        ),
        "SemVer: 0.4.3-alpha precedes 0.4.3"
    );
    assert!(matches!(
        needs("1.0.0").check_compatibility(APP),
        Err(PackError::AppTooOld { .. })
    ));
    assert_eq!(
        pack("x", "1.0.0")
            .validate()
            .unwrap()
            .check_compatibility(APP),
        Ok(())
    );

    // Installing an incompatible pack is refused and leaves no trace.
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());
    let src = pack("x", "1.0.0")
        .set("min_app_version", json!("9.0.0"))
        .write(tmp.path());
    assert!(matches!(
        s.install_from_dir(&src, APP),
        Err(PackError::AppTooOld { .. })
    ));
    assert!(s.list(APP).unwrap().is_empty());
}

// ----- paths, executables, content and limits --------------------------------

fn path_error(path: &str) -> PackError {
    let digest = sha256_hex(b"{}");
    pack("x", "1.0.0")
        .set(
            "files",
            json!([{"path": path, "sha256": digest, "size": 2}]),
        )
        .validate()
        .expect_err(path)
}

#[test]
fn unsafe_paths_are_rejected() {
    for p in [
        "../escape.json",
        "data/../../escape.json",
        "/etc/passwd.txt",
        "C:/Windows/x.json",
        "data\\x.json",
        "./x.json",
        "a//b.json",
        "data/",
        ".hidden.json",
        "data/.git/config.txt",
        "a b.json",
        "naïve.json",
        "noext",
        "manifest.json",
        "MANIFEST.JSON",
        "a/b/c/d/e/f/g/h/i.json",
        "",
    ] {
        assert!(
            matches!(path_error(p), PackError::InvalidPath { .. }),
            "{p}: {:?}",
            path_error(p)
        );
    }
    let long = format!("{}.json", "a".repeat(300));
    assert!(matches!(path_error(&long), PackError::InvalidPath { .. }));
    // Not a data type.
    assert!(matches!(
        path_error("data.yaml"),
        PackError::InvalidPath { .. }
    ));
}

#[test]
fn executable_files_are_rejected_by_extension_and_content() {
    for p in [
        "setup.exe",
        "lib.dll",
        "lib.so",
        "lib.dylib",
        "run.sh",
        "x.py",
        "x.js",
        "x.bat",
        "x.ps1",
        "x.jar",
        "x.wasm",
        "page.html",
        "x.BIN",
        "tools/Run.Command",
        "bundle.zip",
        // SVG (and other XML documents) can carry scripts in forms no
        // substring filter catches, so they are refused outright.
        "arms/lion.svg",
        "arms/Lion.SVG",
        "data.xml",
    ] {
        assert!(
            matches!(path_error(p), PackError::ExecutableFile { .. }),
            "{p}: {:?}",
            path_error(p)
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());
    let refused = |f: Fixture| {
        let src = f.write(tmp.path());
        let err = s.install_from_dir(&src, APP).unwrap_err();
        assert!(s.list(APP).unwrap().is_empty(), "nothing installed");
        err
    };
    for (path, bytes) in [
        ("notes.txt", &b"\x7fELF\x02\x01\x01"[..]),
        ("notes.txt", b"MZ\x90\x00"),
        ("notes.txt", b"\xcf\xfa\xed\xfe\x07"),
        ("notes.txt", b"#!/bin/sh\nrm -rf ~\n"),
        ("data.csv", b"\0asm\x01\0\0\0"),
        ("data.csv", b"PK\x03\x04zip"),
        ("arms.txt", b"<svg><script>alert(1)</script></svg>"),
        (
            "arms.md",
            b"<?xml version=\"1.0\"?><svg onload=\"alert(1)\"/>",
        ),
        ("page.txt", b"<!DOCTYPE html><script>alert(1)</script>"),
    ] {
        assert!(
            matches!(
                refused(pack("x", "1.0.0").file(path, bytes)),
                PackError::ExecutableFile { .. }
            ),
            "{path}"
        );
    }
    for (path, bytes) in [
        ("arms.png", &b"GIF89a"[..]),
        ("arms.jpg", b"\x89PNG\r\n\x1a\n"),
        ("names.json", b"{not json"),
        ("names.txt", b"\xff\xfe\x00bad utf8"),
    ] {
        assert!(
            matches!(
                refused(pack("x", "1.0.0").file(path, bytes)),
                PackError::InvalidContent { .. }
            ),
            "{path}"
        );
    }
    // Review regressions: a namespace-prefixed script and an entity-encoded
    // javascript: URL are refused as .svg and when renamed to text.
    let prefixed: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" \
        xmlns:s=\"http://www.w3.org/2000/svg\"><s:script>alert(1)</s:script></svg>";
    let encoded: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" \
        xmlns:xlink=\"http://www.w3.org/1999/xlink\">\
        <a xlink:href=\"&#x6a;avascript:alert(1)\"><text>x</text></a></svg>";
    // Re-review regression: valid SVG behind a leading XML comment.
    let commented: &[u8] = b"<!--x--><svg xmlns='http://www.w3.org/2000/svg'><s:script \
        xmlns:s='http://www.w3.org/2000/svg'>alert(1)</s:script></svg>";
    for bytes in [prefixed, encoded, commented] {
        for path in ["arms/lion.svg", "arms/lion.txt"] {
            assert!(
                matches!(
                    refused(pack("x", "1.0.0").file(path, bytes)),
                    PackError::ExecutableFile { .. }
                ),
                "{path}"
            );
        }
    }
    // Real data of every image kind is fine.
    let ok = pack("art", "1.0.0")
        .set("category", json!("heraldry-assets"))
        .file("arms/lion.png", b"\x89PNG\r\n\x1a\n....")
        .file("arms/lion.jpg", b"\xff\xd8\xff\xe0....")
        .file("arms/lion.webp", b"RIFF\x04\0\0\0WEBPVP8 ")
        .file(
            "names.csv",
            "name,meaning\nÆthelred,noble counsel\n".as_bytes(),
        );
    let src = ok.write(tmp.path());
    s.install_from_dir(&src, APP).unwrap();
}

#[test]
fn resource_limits_are_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let limits = PackLimits {
        max_files: 3,
        max_file_bytes: 64,
        max_total_bytes: 100,
        max_manifest_bytes: 4096,
        ..PackLimits::default()
    };
    let s = PackStore::with_limits(tmp.path().join("store"), limits);
    let install = |f: Fixture| s.install_from_dir(&f.write(tmp.path()), APP);

    let many = pack("x", "1.0.0")
        .file("a.txt", b"a")
        .file("b.txt", b"b")
        .file("c.txt", b"c");
    assert!(matches!(
        install(many),
        Err(PackError::TooManyFiles { count: 4, limit: 3 })
    ));

    let big = pack("x", "1.0.0").file("big.txt", &[b'a'; 65]);
    assert!(matches!(install(big), Err(PackError::FileTooLarge { .. })));

    let total = pack("x", "1.0.0")
        .file("a.txt", &[b'a'; 60])
        .file("b.txt", &[b'b'; 60]);
    assert!(matches!(
        install(total),
        Err(PackError::PackTooLarge { .. })
    ));

    let wordy = pack("x", "1.0.0").set("description", json!("d".repeat(5000)));
    assert!(matches!(
        install(wordy),
        Err(PackError::ManifestTooLarge { .. })
    ));

    // A file larger on disk than declared is refused before it is read.
    let f = pack("x", "1.0.0");
    let src = f.write(tmp.path());
    fs::write(src.join("places.json"), vec![b' '; 10_000]).unwrap();
    assert!(matches!(
        install_dir(&s, &src),
        Err(PackError::SizeMismatch { .. })
    ));

    // Too many entries in the folder tree (even undeclared) stops the walk.
    let src = pack("x", "1.0.0").write(tmp.path());
    for i in 0..200 {
        fs::write(src.join(format!("junk{i}.txt")), b"x").unwrap();
    }
    assert!(matches!(
        install_dir(&s, &src),
        Err(PackError::TooManyFiles { .. })
    ));
    assert!(s.list(APP).unwrap().is_empty());
}

fn install_dir(s: &PackStore, src: &Path) -> Result<lineage_core::InstallReport, PackError> {
    s.install_from_dir(src, APP)
}

// ----- integrity -------------------------------------------------------------

#[test]
fn integrity_failures_are_detected() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());

    // Altered after the manifest was written (same size).
    let src = pack("x", "1.0.0").write(tmp.path());
    let original = fs::read(src.join("places.json")).unwrap();
    let mut altered = original.clone();
    altered[2] = b'X';
    fs::write(src.join("places.json"), &altered).unwrap();
    assert!(matches!(
        install_dir(&s, &src),
        Err(PackError::ChecksumMismatch { ref path, .. }) if path == "places.json"
    ));

    // Missing and undeclared files.
    let src = pack("x", "1.0.0").file("extra.txt", b"x").write(tmp.path());
    fs::remove_file(src.join("extra.txt")).unwrap();
    assert_eq!(
        install_dir(&s, &src).unwrap_err(),
        PackError::MissingFile("extra.txt".into())
    );
    let src = pack("x", "1.0.0").write(tmp.path());
    fs::create_dir(src.join("sub")).unwrap();
    fs::write(src.join("sub/payload.txt"), b"x").unwrap();
    assert_eq!(
        install_dir(&s, &src).unwrap_err(),
        PackError::UndeclaredFile("sub/payload.txt".into())
    );
    // No manifest.
    let empty = tmp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    assert_eq!(
        install_dir(&s, &empty).unwrap_err(),
        PackError::ManifestMissing
    );
    assert!(s.list(APP).unwrap().is_empty());

    // OS litter is ignored and not copied.
    let src = pack("x", "1.0.0").write(tmp.path());
    fs::write(src.join(".DS_Store"), b"\0\0\0\x01Bud1").unwrap();
    s.install_from_dir(&src, APP).unwrap();
    assert!(!s.root().join("x/.DS_Store").exists());

    // Tampering with an installed pack is reported by list / get.
    fs::write(s.root().join("x/places.json"), &altered).unwrap();
    let listed = s.list(APP).unwrap();
    assert!(
        matches!(
            &listed[0].status,
            PackStatus::IntegrityFailed(PackError::ChecksumMismatch { .. })
        ),
        "{:?}",
        listed[0].status
    );
    assert!(listed[0].manifest.is_some(), "details still shown");
    assert!(matches!(
        s.read_file("x", "places.json"),
        Err(PackError::ChecksumMismatch { .. })
    ));
    fs::write(s.root().join("x/dropped.txt"), b"x").unwrap();
    fs::write(s.root().join("x/places.json"), &original).unwrap();
    assert!(matches!(
        s.get("x", APP).unwrap().status,
        PackStatus::IntegrityFailed(PackError::UndeclaredFile(_))
    ));
}

#[cfg(unix)]
#[test]
fn symlinks_are_rejected_everywhere() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());
    let secret = tmp.path().join("secret.txt");
    fs::write(&secret, b"top secret").unwrap();

    // A declared file that is a link.
    let f = pack("x", "1.0.0").file("notes.txt", b"top secret");
    let src = f.write(tmp.path());
    fs::remove_file(src.join("notes.txt")).unwrap();
    symlink(&secret, src.join("notes.txt")).unwrap();
    assert_eq!(
        install_dir(&s, &src).unwrap_err(),
        PackError::Symlink("notes.txt".into())
    );
    // A linked folder.
    let src = pack("x", "1.0.0").write(tmp.path());
    symlink(tmp.path(), src.join("up")).unwrap();
    assert_eq!(
        install_dir(&s, &src).unwrap_err(),
        PackError::Symlink("up".into())
    );
    // A linked manifest.
    let src = pack("x", "1.0.0").write(tmp.path());
    let real = tmp.path().join("real-manifest.json");
    fs::rename(src.join(MANIFEST_FILE), &real).unwrap();
    symlink(&real, src.join(MANIFEST_FILE)).unwrap();
    assert!(matches!(install_dir(&s, &src), Err(PackError::Symlink(_))));
    // The pack folder itself.
    let src = pack("x", "1.0.0").write(tmp.path());
    let link = tmp.path().join("link-to-pack");
    symlink(&src, &link).unwrap();
    assert!(matches!(install_dir(&s, &link), Err(PackError::Symlink(_))));
    assert!(s.list(APP).unwrap().is_empty());

    // A link planted inside the store is reported, and removing it never
    // follows it.
    fs::create_dir_all(s.root()).unwrap();
    let outside = tmp.path().join("outside");
    pack("planted", "1.0.0").write_to(&outside);
    symlink(&outside, s.root().join("planted")).unwrap();
    let listed = s.list(APP).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].status.is_usable(), "{:?}", listed[0].status);
    s.remove("planted").unwrap();
    assert!(
        outside.join(MANIFEST_FILE).exists(),
        "link target untouched"
    );
}

// ----- install / update / remove ---------------------------------------------

#[test]
fn install_update_and_remove_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());
    assert!(s.list(APP).unwrap().is_empty(), "missing store is empty");

    let v1 = pack("uk", "1.0.0").file("counties/england.csv", b"county\nKent\n");
    let report = s.install_from_dir(&v1.write(tmp.path()), APP).unwrap();
    assert_eq!(report.manifest.version, "1.0.0");
    assert_eq!(report.replaced_version, None);
    let listed = s.list(APP).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "uk");
    assert_eq!(listed[0].status, PackStatus::Verified);
    assert_eq!(
        s.read_file("uk", "counties/england.csv").unwrap(),
        b"county\nKent\n"
    );
    assert!(matches!(
        s.read_file("uk", "counties/../manifest.json"),
        Err(PackError::InvalidPath { .. })
    ));
    assert!(matches!(
        s.read_file("uk", "undeclared.csv"),
        Err(PackError::MissingFile(_))
    ));
    verify_dir(&s.root().join("uk"), s.limits()).unwrap();

    // Update replaces it.
    let v2 = pack("uk", "1.1.0").file("counties/scotland.csv", b"county\nFife\n");
    let report = s.install_from_dir(&v2.write(tmp.path()), APP).unwrap();
    assert_eq!(report.replaced_version.as_deref(), Some("1.0.0"));
    let m = s.get("uk", APP).unwrap().manifest.unwrap();
    assert_eq!(m.version, "1.1.0");
    assert!(
        !s.root().join("uk/counties/england.csv").exists(),
        "old files gone"
    );

    // A failed update keeps the installed version intact.
    let bad = pack("uk", "2.0.0").file("evil.sh", b"#!/bin/sh");
    assert!(s.install_from_dir(&bad.write(tmp.path()), APP).is_err());
    let src = pack("uk", "2.0.0").write(tmp.path());
    fs::write(src.join("places.json"), b"{\"tampered\":1}").unwrap();
    assert!(s.install_from_dir(&src, APP).is_err());
    let still = s.get("uk", APP).unwrap();
    assert_eq!(still.status, PackStatus::Verified);
    assert_eq!(still.manifest.unwrap().version, "1.1.0");
    let hidden: Vec<String> = fs::read_dir(s.root())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(hidden, ["uk"], "no staging or backup folders left behind");

    // Remove.
    s.remove("uk").unwrap();
    assert!(s.list(APP).unwrap().is_empty());
    assert_eq!(s.remove("uk"), Err(PackError::NotInstalled("uk".into())));
    assert!(matches!(s.remove("../store"), Err(PackError::InvalidId(_))));
    assert!(matches!(s.remove(".."), Err(PackError::InvalidId(_))));
    assert!(s.root().exists(), "the store folder itself stays");
}

#[test]
fn interrupted_updates_are_recovered() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());
    s.install_from_dir(&pack("uk", "1.0.0").write(tmp.path()), APP)
        .unwrap();
    // Simulate a crash between moving the old version aside and moving
    // the new one in, with a half-written staging folder.
    fs::rename(s.root().join("uk"), s.root().join(".previous-uk")).unwrap();
    fs::create_dir(s.root().join(".staging-uk-123")).unwrap();
    fs::write(s.root().join(".staging-uk-123/places.json"), b"{").unwrap();
    assert!(
        s.list(APP).unwrap().is_empty(),
        "hidden folders are not packs"
    );

    let m = PackManager::open(s.clone(), APP).unwrap();
    assert_eq!(m.get("uk").unwrap().status, PackStatus::Verified);
    assert!(!s.root().join(".staging-uk-123").exists());
    assert!(!s.root().join(".previous-uk").exists());
}

#[test]
fn a_folder_whose_manifest_names_another_id_is_flagged() {
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path());
    pack("real", "1.0.0").write_to(&s.root().join("fake"));
    let listed = s.list(APP).unwrap();
    assert!(matches!(
        listed[0].status,
        PackStatus::InvalidManifest(PackError::IdMismatch { .. })
    ));
    fs::create_dir_all(s.root().join("nomanifest")).unwrap();
    assert_eq!(
        s.get("nomanifest", APP).unwrap().status,
        PackStatus::InvalidManifest(PackError::ManifestMissing)
    );
    fs::create_dir_all(s.root().join("Bad Name")).unwrap();
    let names: Vec<String> = s.list(APP).unwrap().into_iter().map(|p| p.id).collect();
    assert_eq!(names, ["Bad Name", "fake", "nomanifest"], "sorted");
}

// ----- manager: dependencies and conflicts -----------------------------------

fn manager(tmp: &Path, packs: &[Fixture]) -> PackManager {
    let s = store(tmp);
    for f in packs {
        s.install_from_dir(&f.write(tmp), APP).unwrap();
    }
    PackManager::open(s, APP).unwrap()
}

#[test]
fn enabling_pulls_in_dependencies_and_disabling_cascades() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = manager(
        tmp.path(),
        &[
            pack("base", "1.2.0"),
            pack("uk", "1.0.0").dep("base", Some("1.0.0")),
            pack("kent", "1.0.0")
                .dep("uk", None)
                .set("category", json!("historical-places")),
        ],
    );
    assert_eq!(m.enable("kent").unwrap(), ["base", "uk", "kent"]);
    assert_eq!(m.active().collect::<Vec<_>>(), ["base", "kent", "uk"]);
    assert_eq!(m.load_order(), ["base", "uk", "kent"], "dependencies first");
    assert_eq!(m.enable("kent").unwrap(), Vec::<String>::new(), "no-op");
    assert_eq!(m.dependents("base"), ["kent", "uk"]);
    let gaz: Vec<&str> = m
        .active_in(PackCategory::Gazetteer)
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(gaz, ["base", "uk"]);
    assert!(!m.read_file("kent", "places.json").unwrap().is_empty());

    assert_eq!(m.disable("uk"), ["kent", "uk"]);
    assert_eq!(m.active().collect::<Vec<_>>(), ["base"]);
    assert!(m.disable("uk").is_empty(), "already off");
    assert!(matches!(
        m.read_file("kent", "places.json"),
        Err(PackError::Unusable(_))
    ));
}

#[test]
fn missing_or_old_dependencies_and_cycles_refuse_enable() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = manager(
        tmp.path(),
        &[
            pack("base", "1.0.0"),
            pack("needs-new", "1.0.0").dep("base", Some("2.0.0")),
            pack("needs-ghost", "1.0.0").dep("ghost", None),
            pack("ping", "1.0.0").dep("pong", None),
            pack("pong", "1.0.0").dep("ping", None),
        ],
    );
    assert_eq!(
        m.enable("needs-new"),
        Err(PackError::MissingDependency {
            id: "needs-new".into(),
            dependency: "base".into(),
            requirement: Some("2.0.0".into())
        })
    );
    assert!(matches!(
        m.enable("needs-ghost"),
        Err(PackError::MissingDependency { ref dependency, .. }) if dependency == "ghost"
    ));
    assert!(matches!(
        m.enable("ping"),
        Err(PackError::DependencyCycle(_))
    ));
    assert_eq!(
        m.enable("nope"),
        Err(PackError::NotInstalled("nope".into()))
    );
    assert_eq!(m.active().count(), 0, "nothing changed");

    // The same packs from a stored preference are reported, not fatal.
    m.set_enabled_from_storage("needs-new,needs-ghost,ping,pong,base,elsewhere");
    assert_eq!(m.active().collect::<Vec<_>>(), ["base"]);
    assert!(matches!(
        m.issue("needs-new"),
        Some(PackIssue::MissingDependency { .. })
    ));
    assert!(matches!(
        m.issue("needs-ghost"),
        Some(PackIssue::MissingDependency { .. })
    ));
    assert_eq!(m.issue("ping"), Some(&PackIssue::DependencyCycle));
    assert_eq!(m.issue("elsewhere"), Some(&PackIssue::NotInstalled));
    assert_eq!(m.missing_requested(), ["elsewhere"]);
    assert_eq!(
        m.enabled_for_storage(),
        "base,elsewhere,needs-ghost,needs-new,ping,pong",
        "the preference is kept as stored"
    );
}

#[test]
fn conflicts_are_refused_and_resolved_deterministically() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = manager(
        tmp.path(),
        &[
            pack("alpha", "1.0.0"),
            pack("beta", "1.0.0").conflicts(&["alpha"]),
            pack("gamma", "1.0.0").dep("beta", None),
        ],
    );
    m.enable("alpha").unwrap();
    assert_eq!(
        m.enable("beta"),
        Err(PackError::Conflict {
            id: "beta".into(),
            other: "alpha".into()
        })
    );
    assert!(matches!(m.enable("gamma"), Err(PackError::Conflict { .. })));
    m.disable("alpha");
    m.enable("gamma").unwrap();
    assert!(
        matches!(m.enable("alpha"), Err(PackError::Conflict { .. })),
        "declared by either side"
    );

    // A stored preference with both: the lower id wins, and packs needing
    // the loser drop out too — in whatever order the ids were stored.
    for stored in ["alpha,beta,gamma", "gamma,beta,alpha", "beta,gamma,alpha"] {
        m.set_enabled_from_storage(stored);
        assert_eq!(m.active().collect::<Vec<_>>(), ["alpha"], "{stored}");
        assert_eq!(m.issue("beta"), Some(&PackIssue::Conflict("alpha".into())));
        assert!(matches!(
            m.issue("gamma"),
            Some(PackIssue::MissingDependency { .. })
        ));
    }
    // Junk is dropped from the preference.
    m.set_enabled_from_storage(" alpha ,, Bad Id,../x");
    assert_eq!(m.enabled_for_storage(), "alpha");
}

#[test]
fn manager_install_update_remove_keeps_preferences_consistent() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = manager(tmp.path(), &[pack("base", "1.0.0")]);
    let uk = pack("uk", "1.0.0").dep("base", None);
    m.install_from_dir(&uk.write(tmp.path())).unwrap();
    m.enable("uk").unwrap();
    assert_eq!(m.active().collect::<Vec<_>>(), ["base", "uk"]);

    // Updating an enabled pack keeps it enabled.
    let report = m
        .install_from_dir(&pack("uk", "1.1.0").dep("base", None).write(tmp.path()))
        .unwrap();
    assert_eq!(report.replaced_version.as_deref(), Some("1.0.0"));
    assert!(m.is_active("uk"));

    // A damaged installed pack is shown but deactivated.
    fs::write(
        m.store().root().join("base/places.json"),
        b"{\"x\":0000000000}",
    )
    .unwrap();
    m.refresh().unwrap();
    assert!(matches!(m.issue("base"), Some(PackIssue::Unusable(_))));
    assert!(matches!(
        m.issue("uk"),
        Some(PackIssue::MissingDependency { .. })
    ));
    assert_eq!(m.enable("base"), Err(PackError::Unusable("base".into())));
    // Reinstalling repairs it.
    m.install_from_dir(&pack("base", "1.0.0").write(tmp.path()))
        .unwrap();
    assert_eq!(m.active().collect::<Vec<_>>(), ["base", "uk"]);

    // Removing a dependency disables its dependents.
    assert_eq!(m.remove("base").unwrap(), ["base", "uk"]);
    assert_eq!(m.active().count(), 0);
    assert_eq!(m.packs().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["uk"]);
    assert_eq!(
        m.remove("base"),
        Err(PackError::NotInstalled("base".into()))
    );
    assert_eq!(m.enabled_for_storage(), "");
}

#[test]
fn the_manager_never_needs_the_store_to_exist() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = PackManager::open(PackStore::new(tmp.path().join("nowhere")), APP).unwrap();
    assert_eq!(m.packs().count(), 0);
    m.set_enabled_from_storage("uk");
    assert_eq!(m.issue("uk"), Some(&PackIssue::NotInstalled));
    assert!(
        !tmp.path().join("nowhere").exists(),
        "opening creates nothing"
    );
}
