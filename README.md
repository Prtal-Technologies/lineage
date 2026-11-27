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

CI runs on Forgejo Actions (`.forgejo/workflows/`). `ci.yml` runs `cargo test --locked --workspace` and `cargo clippy --locked --workspace --all-targets -- -D warnings` on the `ubuntu-latest` and `macos-arm64` runners for pushes to `develop`/`main` and for pull requests. Forgejo has no Windows runner, so Windows is covered by the release cross-build only.

`release.yml` runs on `v*` tags (e.g. `git tag v0.1.0 && git push origin v0.1.0`) and on manual `workflow_dispatch`. It builds four archives and uploads each as a workflow artifact:

| Archive | Runner | Target |
|---|---|---|
| `lineage-<version>-linux-x64.tar.gz` | `ubuntu-latest` | `x86_64-unknown-linux-gnu` |
| `lineage-<version>-windows-x64.zip` (`lineage.exe`) | `ubuntu-latest` | `x86_64-pc-windows-gnu` (mingw-w64 cross-build) |
| `lineage-<version>-macos-arm64.tar.gz` | `macos-arm64` | `aarch64-apple-darwin` |
| `lineage-<version>-macos-x64.tar.gz` | `macos-arm64` | `x86_64-apple-darwin` |

`<version>` is the tag name (or the commit SHA for manual runs), with any character outside `A-Za-z0-9._-` replaced by `-`. On `v*` tags a Forgejo Release is created or updated with all four archives plus `SHA256SUMS.txt`. Tags containing `-` (e.g. `v0.2.0-rc.1`) are marked as pre-releases. To run a binary:

```sh
tar -xzf lineage-<version>-linux-x64.tar.gz && ./lineage           # Linux (x86_64)
tar -xzf lineage-<version>-macos-arm64.tar.gz && ./lineage         # macOS Apple Silicon
tar -xzf lineage-<version>-macos-x64.tar.gz && ./lineage           # macOS Intel
xattr -d com.apple.quarantine lineage                               # macOS, if Gatekeeper blocks the unsigned binary
```

On Windows, extract `lineage-<version>-windows-x64.zip` and run `lineage.exe` (SmartScreen may warn because the binary is unsigned).

Canvas: drag to pan, Ctrl/Cmd+scroll or pinch to zoom, click to select.
Shortcuts: Ctrl/Cmd+N new, +O open, +S save, Shift+Ctrl/Cmd+S save as, +0 fit all,
+Z undo, Shift+Ctrl/Cmd+Z or Ctrl/Cmd+Y redo (when no text field is focused; up to
100 steps, and typing in one inspector field counts as a single step).
