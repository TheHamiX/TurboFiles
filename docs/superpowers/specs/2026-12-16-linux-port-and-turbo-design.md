# Rustyfiles Linux Port & Performance Turbo Design

**Date:** 2026-12-16
**Branch:** `linux-turbo`
**Fork:** `TheHamiX/rustyfiles` (upstream: `gelenmedya/rustyfiles`)
**Target Platform:** Fedora Linux 45 (GNOME / Wayland, x86_64)

## 1. Intent & Why

Bring the full `rustyfiles` experience (tabs, dual panes, archives-as-folders, Quick Look-style previews, media/document converters, bulk rename, instant name search, etc.) natively to Linux (Fedora Wayland), and make its file I/O, directory listing, search/indexing, and bulk operations substantially faster and more capable than the initial `rf-linux` scaffolding.

## 2. Approaches Considered & Selected

- **Approach 1 (Selected): Bring up `rf-app` on Linux first, then turbo-optimize incrementally.**
  Wire `crates/rf-app` to `rf-linux` under `#[cfg(target_os = "linux")]`, isolate Windows-only crates (`rf-win`, `rf-elevate`, `velopack`, `windows-registry`, `rf-glass`) behind `#[cfg(windows)]`, get a live Wayland window running, then profile and upgrade `rf-linux` and `rf-core` against real benchmarks on this hardware.
- **Approach 2 (Rejected): Optimize `rf-linux` and `rf-core` headless first, wire UI later.**
  Delays a working GUI until the end of Phase 1 and prevents measuring real UI-to-disk responsiveness early.
- **Approach 3 (Rejected): Build a new slim Linux UI from scratch on `rf-core`.**
  Throws away the extensive existing `rf-app` feature set and GPUI interface work.

## 3. Scope & Goals

### Phase 1: Native Linux GUI Port (`rf-app` on Wayland)
1. Fork `gelenmedya/rustyfiles` to `TheHamiX/rustyfiles`, clone locally with `upstream` configured, work on `linux-turbo`.
2. Wire `crates/rf-app` to `rf-linux` on `target_os = "linux"` and isolate Windows-only dependencies behind `#[cfg(windows)]` (no breaking changes to Windows/macOS `cfg` targets).
3. Resolve compilation errors and missing platform shims in `rf-linux` / `rf-app`, and verify a working `rustyfiles` window launches natively on Fedora Wayland using an isolated config directory (`RUSTYFILES_CONFIG_DIR`).

### Phase 2: Reproducible Linux Benchmarks & Turbo Engine
1. Create reproducible Linux benchmarks on local hardware (100k-file folder listing, 10k small-file copy, large-file copy, bulk delete, search/index).
2. **Directory Listing:** Replace naive `std::fs::read_dir` in `rf-linux` with `getdents64` + parallel `statx` (minimizing syscalls, never blocking the UI thread).
3. **Copy/Move Engine:** Use `FICLONE` (instant CoW reflink on Btrfs/XFS), `copy_file_range` (in-kernel zero-copy), and parallel worker pool / `io_uring` for small files.
4. **Delete & Linux Integration:** Parallel `unlinkat` bulk deletion, full freedesktop Trash integration, accurate drive/mount detection, and faster search/indexing in `rf-core`.

## 4. Non-Goals & Constraints (Anti-Goals)

- **Never block the UI thread:** All disk, shell, and network work runs on background executors.
- **Never run `cargo fmt`** or reformat untouched upstream lines.
- **No unmeasured speed claims:** Every optimization must be backed by before/after benchmark numbers on this machine.
- **Keep Windows/macOS compatibility intact:** Isolate Linux/Windows specifics cleanly with `cfg` attributes.
- **Test safely:** Always launch dev/test windows with `RUSTYFILES_CONFIG_DIR=<empty_dir>` and `RUSTYFILES_MULTI_INSTANCE=1`.
