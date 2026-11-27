# Lineage

A simple, fast, local-first cross-platform genealogy application for Windows, Linux, and macOS, built in Rust with `eframe`/`egui` (`DEC-0008`).

## Workspace

| Crate | Purpose |
|---|---|
| `crates/lineage-core` | Headless domain model (`TreeDocument`), deterministic generational `TreeLayoutEngine`, atomic `.lineage` JSON save/load. No GUI dependencies. |
| `crates/lineage-app` | `eframe`/`egui` desktop binary `lineage`: pan/zoom tree canvas, Fit All, search-and-center, native Open/Save/Save As, inspector. |

```sh
cargo test                       # all unit tests
cargo build --release            # produces target/release/lineage
cargo run --release -p lineage-app -- path/to/tree.lineage
```

Canvas: drag to pan, Ctrl/Cmd+scroll or pinch to zoom, click to select.
Shortcuts: Ctrl/Cmd+N new, +O open, +S save, Shift+Ctrl/Cmd+S save as, +0 fit all.
