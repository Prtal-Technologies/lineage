# Large-tree performance baseline (v0.4.9-alpha, TASK-0129)

ROADMAP 7.1. This page records **measured** timings of Lineage's core hot paths on synthetic
trees of 1,000, 5,000 and 10,000 people, the bottlenecks found and fixed, and the **targets**
future changes are held to. Measured numbers and targets are kept in separate tables; a target
is a goal, not a measurement.

## How to reproduce

The trees come from `lineage_core::synthetic::generate(people, seed)`: a deterministic
(SplitMix64) multi-generational generator. It builds exactly the requested number of people
from founding couples onward, with married-in partners, 0–7 children per couple, occasional
second marriages, ~3% cousin marriages (pedigree collapse), plausible birth/death/marriage
dates (`15 Mar 1702`, `Abt 1740`, `1801`), places, middle names and notes. Every link goes
through the normal `TreeDocument` API, so all invariants hold. Generated trees are free of
validation errors (the test asserts it). The same seed always gives the same tree on every
platform.

```sh
# release (the numbers below)
cargo test --locked --release -p lineage-core --test large_tree_baseline -- --ignored --nocapture
# debug
cargo test --locked -p lineage-core --test large_tree_baseline -- --ignored --nocapture
```

The test prints a Markdown table. Each figure is the **median** of 5 runs (3 for 10,000
people) after one untimed warm-up, with seed `0x11aea6e`. The normal `cargo test` run only
runs the 1,000-person correctness pass (`hot_paths_work_on_a_thousand_people`); the timed
baseline is `#[ignore]`d so CI timing noise cannot fail a build.

| Operation | API measured |
|---|---|
| View | `TreeView::compute(doc, BranchFocus::All, ∅)` |
| Layout | `TreeView::layout` → `TreeLayoutEngine::layout` (the "TreeLayout::compute" step) |
| Search | `TreeDocument::search_people("mary")` (the canvas search) |
| Validate | `validation::validate` |
| Duplicates | `duplicates::scan_duplicates(doc, 200)` |
| Save / load | `file::to_json`, `file::from_json` (parse + full invariant check) |

## Measured environment

| | |
|---|---|
| Machine | Apple M2, 8 CPU cores (`hw.ncpu`), 8 GB RAM |
| OS | macOS 27.2.1 (build 26B131), aarch64 |
| Toolchain | rustc 1.100.1 (2026-11-25) |
| Release profile | workspace `[profile.release]`: `lto = "thin"`, `codegen-units = 1` |
| Date | 2026-11-29 (power and background load not controlled) |

Only this one machine was measured. Windows and Linux have **not** been timed; run the command
above on them and append a table here.

## Measured: release build (after the fixes in this task)

All times in milliseconds.

| Operation | 1,000 | 5,000 | 10,000 |
|---|---:|---:|---:|
| `synthetic::generate` | 1.89 | 9.58 | 22.40 |
| `TreeView::compute` | 0.27 | 1.62 | 3.17 |
| `TreeLayoutEngine::layout` | 1.64 | 8.94 | 19.08 |
| `TreeDocument::search_people` | 0.24 | 1.10 | 2.42 |
| `validation::validate` | 2.39 | 12.40 | 26.08 |
| `duplicates::scan_duplicates` | 10.81 | 147.92 | 523.62 |
| `file::to_json` | 0.48 | 2.68 | 5.04 |
| `file::from_json` | 3.51 | 19.79 | 44.30 |

## Measured: debug build (after the fixes)

| Operation | 1,000 | 5,000 | 10,000 |
|---|---:|---:|---:|
| `synthetic::generate` | 18.24 | 111.53 | 256.71 |
| `TreeView::compute` | 2.54 | 15.09 | 32.22 |
| `TreeLayoutEngine::layout` | 16.20 | 98.04 | 224.19 |
| `TreeDocument::search_people` | 1.74 | 8.48 | 16.77 |
| `validation::validate` | 21.60 | 117.70 | 260.04 |
| `duplicates::scan_duplicates` | 86.60 | 1,017.40 | 3,626.79 |
| `file::to_json` | 12.06 | 64.25 | 123.51 |
| `file::from_json` | 41.05 | 256.68 | 542.34 |

Debug builds are about 7–25× slower and are for development only; shipped binaries are release builds.

## Bottlenecks found and fixed

The first release run (same machine, same seed, before any change) showed quadratic growth:
doubling 5,000 → 10,000 people multiplied layout and load times by about 4.

| Operation (release, 10,000 people) | Before | After | Speed-up |
|---|---:|---:|---:|
| `TreeLayoutEngine::layout` | 615.78 ms | 19.08 ms | 32× |
| `file::from_json` | 1,073.61 ms | 44.30 ms | 24× |
| `synthetic::generate` (uses `link_parent`) | 1,851.37 ms¹ | 22.40 ms | 83× |
| `duplicates::scan_duplicates` | 676.09 ms | 523.62 ms | 1.3× |

¹ The old harness timed `synthetic::generate` once without a warm-up; every other "Before"
figure, and every "After" figure, is a median after a warm-up.

1. **`TreeDocument::parents_of` / `partners_of` scanned every link** (O(L) per call). Layout,
   ancestor walks, `can_link_parent` and loading call them once per person or link, so whole-tree
   work was O(N·L). `TreeDocument` now keeps a private reverse index (`LinkIndex`: (child,
   parent) pairs and both orientations of each partnership) that every mutation updates, so
   both lookups are O(log n + k). The index is derived from the links alone, so equality, the
   file format and the public API are unchanged. The unit test
   `link_index_tracks_every_mutation` checks after each kind of edit, subset projection, merge
   and file round trip that the index matches one rebuilt from scratch.
2. **`can_link_parent` scanned every partnership** to check that no couple would become
   ancestor and descendant. It now walks only the partners of the smaller of the two affected
   sets (ancestors-and-self of the parent, descendants-and-self of the child). This, with (1),
   is what made `from_json` linear-ish (every loaded link is re-checked).
3. **Duplicate scan**: candidate pairs are still compared within same-initial blocks (by design;
   see `duplicates.rs`), so the scan stays roughly O(N²/k). Surname conflicts are now checked
   before given names, so the most common rejection formats no strings. The scan runs on a
   background thread with cooperative cancellation and a bounded result list, so it never
   blocks the UI. The synthetic tree is close to a worst case (30 given names, 50 surnames).

## Canvas rendering: viewport culling

`LineageApp::canvas` already skipped cards whose screen rectangle missed the canvas, but every
partner connector and parent→child junction was turned into shapes on every frame. The canvas
now computes the visible **world** rectangle once per frame (`Camera::visible_world`, grown by
`CULL_MARGIN_PX` = 8 screen pixels so straddling strokes and outlines still draw) and checks
each item's world bounding box before any screen transform, shape or text layout:

* cards: the card's layout rect (text layout happens only for painted cards);
* partner connectors: the union of both partners' cards (the straight or diagonal line lies
  inside it);
* junctions: the union of parents' and children's cards, drops and bus (`junction_bounds`),
  which also covers the relationship-path and succession highlight segments.

`canvas_culls_offscreen_cards_and_connectors` (in `lineage-app`) uses a 2,000-person synthetic
tree: Fit All paints every card and connector; zoomed to 1× on one person, that card and every
card on screen are painted while far fewer than 200 cards and under a quarter of the connectors
are; panned far away, nothing is painted. Frame time was not measured. The minimap still draws
every card as a small rectangle (one shape per person), which is the remaining O(N) per frame.

## Targets

These are goals, not measurements. On the reference machine above (release build):

| Operation | Target at 10,000 people | Measured | Status |
|---|---|---:|---|
| Layout (refresh after an edit) | ≤ 50 ms | 19.08 ms | meets |
| View computation | ≤ 10 ms | 3.17 ms | meets |
| Search keystroke | ≤ 16 ms (one frame) | 2.42 ms | meets |
| Validate Tree (live refresh) | ≤ 100 ms | 26.08 ms | meets |
| Open (`from_json`) | ≤ 250 ms | 44.30 ms | meets |
| Save (`to_json`) | ≤ 100 ms | 5.04 ms | meets |
| Find Duplicates (background) | ≤ 2 s, cancellable | 523.62 ms | meets |
| Canvas frame, zoomed in | painting proportional to visible cards | culled (tested) | meets (not timed) |
| Every operation, 5,000 → 10,000 people | grows ≤ ~2.5× | 1.88–2.34× except duplicates (3.54×) | duplicates by design |

Any change that makes a measured number miss its target should either be fixed or update this
page with the reason.
