//! Large-tree performance baseline (TASK-0129, ROADMAP 7.1).
//!
//! The default test run checks that every hot path works on a 1,000-person
//! synthetic tree (fast in debug builds). The full baseline over 1,000,
//! 5,000 and 10,000 people is `#[ignore]`d; run it with
//!
//! ```text
//! cargo test --release -p lineage-core --test large_tree_baseline -- --ignored --nocapture
//! cargo test           -p lineage-core --test large_tree_baseline -- --ignored --nocapture
//! ```
//!
//! and record the printed table in `docs/architecture/performance-baseline.md`.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use lineage_core::file::{from_json, to_json};
use lineage_core::focus::{BranchFocus, TreeView};
use lineage_core::synthetic::generate;
use lineage_core::{scan_duplicates, validate, LayoutConfig, TreeDocument, TreeLayoutEngine};

const SEED: u64 = 0x1_1AE_A6E;

/// Median of `runs` timings of `f` (after one untimed warm-up).
fn time<T>(runs: usize, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut out = f();
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        out = f();
        samples.push(start.elapsed());
    }
    samples.sort();
    (samples[samples.len() / 2], out)
}

fn ms(d: Duration) -> String {
    format!("{:.2}", d.as_secs_f64() * 1000.0)
}

/// Runs every measured operation once on `doc` and checks the results are
/// sensible; returns `(operation, median)` rows.
fn measure(doc: &TreeDocument, runs: usize) -> Vec<(&'static str, Duration)> {
    let n = doc.len();
    let engine = TreeLayoutEngine::new(LayoutConfig::default());
    let mut rows = Vec::new();

    let (d, view) = time(runs, || {
        TreeView::compute(doc, BranchFocus::All, &BTreeSet::new())
    });
    assert_eq!(view.visible.len(), n);
    rows.push(("TreeView::compute (All)", d));

    let (d, layout) = time(runs, || view.layout(doc, &engine));
    assert_eq!(layout.nodes.len(), n);
    rows.push(("TreeLayoutEngine::layout", d));

    let (d, hits) = time(runs, || doc.search_people("mary"));
    assert!(!hits.is_empty());
    rows.push(("TreeDocument::search_people", d));

    let (d, report) = time(runs, || validate(doc));
    // Synthetic trees are built to be plausible: no structural errors.
    assert_eq!(report.error_count(), 0, "{:?}", report.issues.first());
    rows.push(("validation::validate", d));

    let (d, _) = time(runs, || scan_duplicates(doc, 200));
    rows.push(("duplicates::scan_duplicates", d));

    let (d, json) = time(runs, || to_json(doc));
    rows.push(("file::to_json", d));

    let (d, back) = time(runs, || from_json(&json).expect("round trip"));
    assert_eq!(&back, doc);
    rows.push(("file::from_json", d));
    rows
}

#[test]
fn hot_paths_work_on_a_thousand_people() {
    let doc = generate(1_000, SEED);
    assert_eq!(doc.len(), 1_000);
    measure(&doc, 1);
}

#[test]
#[ignore = "baseline: run explicitly with --ignored --nocapture (ideally --release)"]
fn large_tree_baseline() {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "\nLineage large-tree baseline ({profile}, {} {}, seed {SEED:#x}, median of runs)",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!("| people | operation | median ms |");
    println!("|---:|---|---:|");
    for n in [1_000, 5_000, 10_000] {
        let start = Instant::now();
        let doc = generate(n, SEED);
        let gen = start.elapsed();
        assert_eq!(doc.len(), n);
        println!("| {n} | synthetic::generate | {} |", ms(gen));
        let runs = if n >= 10_000 { 3 } else { 5 };
        for (op, d) in measure(&doc, runs) {
            println!("| {n} | {op} | {} |", ms(d));
        }
    }
}
