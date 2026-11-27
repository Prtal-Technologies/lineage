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

`Cargo.lock` is committed; CI and release builds use `--locked`.

## CI and releases

`.github/workflows/ci.yml` runs `cargo test --locked` and `cargo clippy --all-targets -- -D warnings` on Ubuntu, Windows, and macOS for every push and pull request. Pushing a `v*` tag (e.g. `git tag v0.1.0 && git push origin v0.1.0`) or running the workflow manually (`workflow_dispatch`) also builds release binaries and uploads them as workflow artifacts: `lineage-linux-x64`, `lineage-macos-arm64` and `lineage-macos-x64` each contain a `.tar.gz` with `lineage` (executable bit preserved); `lineage-windows-x64` contains a `.zip` with `lineage.exe`. GitHub wraps every artifact download in an outer `.zip`, so unzip that first, then:

```sh
tar -xzf lineage-<version>-linux-x64.tar.gz && ./lineage           # Linux (x86_64)
tar -xzf lineage-<version>-macos-arm64.tar.gz && ./lineage         # macOS Apple Silicon
tar -xzf lineage-<version>-macos-x64.tar.gz && ./lineage           # macOS Intel
xattr -d com.apple.quarantine lineage                               # macOS, if Gatekeeper blocks the unsigned binary
```

On Windows, extract `lineage-<version>-windows-x64.zip` and run `lineage.exe` (SmartScreen may warn because the binary is unsigned).

Canvas: drag to pan, Ctrl/Cmd+scroll or pinch to zoom, click to select.
Shortcuts: Ctrl/Cmd+N new, +O open, +S save, Shift+Ctrl/Cmd+S save as, +0 fit all.
