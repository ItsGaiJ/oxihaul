# Oxihaul

A native download manager in Rust. `PLAN.md` holds the full plan; work on one stage at a time, in order.

## Rules that don't change

1. No web technology in the desktop app: no Chromium, Tauri or webview.
2. Copying a link never opens a window.
3. Closing the window never stops a download.
4. No activation, no account, no PC limit, no tracking.
5. A download is never lost. If Oxihaul can't take it, the browser keeps it.
6. Everything builds and passes its tests on Windows, macOS and Linux, even while only Windows is released.

## Code

- **System-specific code lives only in `crates/platform`.** No `cfg(windows)`, `cfg(unix)` or `target_os` anywhere else, except build scripts and the line that hides the Windows console. Other crates call one shared function and never ask which system they're on.
- `interprocess`, `directories`, `auto-launch`, `notify-rust`, `global-hotkey` and `arboard` are used only inside `platform`.
- A feature missing on one system returns `Unsupported`. It never crashes.
- `engine` never depends on Slint or browser code.
- Paths use `Path` and `PathBuf`, never text with fixed slashes.
- Saving progress always goes in this order: write the data, flush it to disk, then record it in SQLite.
- Never log cookies or full links. File names and messages from outside are untrusted.
- Downloads use HTTP/1.1 only. With HTTP/2, all segments would share one connection.
- Changing a database table means raising the schema version and adding a migration.

## Checks

Run these before calling anything done. CI runs them on all three systems.

    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked
    cargo test --workspace --locked
    cargo deny check

`crates/platform/tests/boundaries.rs` enforces the system-code rule. `crates/cli/tests/kill.rs` kills and resumes downloads, and takes about a minute.

Tick an item in `PLAN.md` only when its tests pass.
