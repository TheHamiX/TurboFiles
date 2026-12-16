# Phase 1: Native Linux GUI Port Implementation Plan

> **Goal:** Make `crates/rf-app` (`rustyfiles` binary) compile cleanly on Fedora Linux using `crates/rf-linux` as the `rf-win` backend, with minimal diff against upstream and zero regressions to `rf-linux` / `rf-core` / `rf-archive`.

**Spec:** `docs/superpowers/specs/2026-12-16-linux-port-and-turbo-design.md`

## Global Constraints
- Never run `cargo fmt` or reformat untouched lines.
- Never run `sudo`; if Fedora `-devel` packages are missing during `-sys` builds, stop and report the exact `sudo dnf install` command to the user.
- Keep `#[cfg(windows)]` code paths intact.
- Keep commits small, focused, with plain-English titles under 72 chars.

## Tasks
1. **Wire `rf-linux` as `rf-win` on Linux** in `crates/rf-app/Cargo.toml` under `[target.'cfg(target_os = "linux")'.dependencies]`.
2. **Create `crates/rf-app/src/gpui_windows_shim.rs`** (`#[cfg(not(windows))]`) matching `gpui_windows::{KEEP_ACTIVE_LOOK, SMOOTH_SCROLL, set_frame_dark, dnd_hint, hybrid}` and alias it in the ~13 `rf-app` files that reference `gpui_windows`.
3. **Probe `cargo check -p rf-app --lib`** to detect any missing Fedora `-devel` system libraries (`wayland`, `xkbcommon`, `xcb`, `vulkan`, `fontconfig`, `freetype2`, `libudev`, `alsa`) before attempting full Rust fixes.
4. **Gate direct Windows APIs in `crates/rf-app/src/`** (`windows::*`, `std::os::windows::*`, `velopack`, `windows_registry`) and fill any missing `rf_win` symbols in `crates/rf-linux` until `cargo check -p rf-app --bin rustyfiles` passes.
5. **Build & Verify:** `cargo build --profile fast -p rf-app --bin rustyfiles` and `cargo test -p rf-linux -p rf-core`.
