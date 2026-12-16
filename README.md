<div align="center">

# rustyfiles — Linux Turbo Edition

**A native Linux (Wayland / GPUI) high-performance fork of [rustyfiles](https://github.com/gelenmedya/rustyfiles).**  
Tabs, dual panes, archives as folders, Quick Look-style previews, and a kernel-accelerated Linux I/O engine that never freezes the UI.

<p>
  <a href="https://github.com/TheHamiX/rustyfiles/releases/latest"><img alt="Download AppImage (x86_64)" src="https://img.shields.io/badge/Download_AppImage-x86__64-ff6a1a?style=for-the-badge&logo=linux&logoColor=white"></a>
  <a href="https://github.com/TheHamiX/rustyfiles"><img alt="Linux Wayland / GPUI" src="https://img.shields.io/badge/Wayland_%2F_GPUI-Native-232326?style=for-the-badge&logo=wayland&logoColor=white"></a>
  <img alt="Rust 2024" src="https://img.shields.io/badge/Rust-100%25_Native-232326?style=for-the-badge&logo=rust&logoColor=white">
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/License-MIT-3d3d44?style=for-the-badge"></a>
  <a href="https://github.com/gelenmedya/rustyfiles"><img alt="Upstream" src="https://img.shields.io/badge/Upstream-gelenmedya%2Frustyfiles-232326?style=for-the-badge&logo=github&logoColor=white"></a>
</p>

</div>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>52.6 ms</h3>to list 100,000 files<br><sub>2.0× faster (best: 46.4 ms)</sub></td>
    <td align="center" width="25%"><h3>160.3×</h3>faster copy of 10k small files<br><sub>202.1 ms vs 32,395.3 ms baseline</sub></td>
    <td align="center" width="25%"><h3>5.05 GB/s</h3>single-file copy throughput<br><sub>50.7 ms for 256 MiB (12.4×)</sub></td>
    <td align="center" width="25%"><h3>1.43 ms</h3>to search 20,000 files<br><sub>13.95M entries/s parallel scan</sub></td>
  </tr>
</table>

---

## Why This Fork Exists

[`gelenmedya/rustyfiles`](https://github.com/gelenmedya/rustyfiles) built an exceptional GPU-accelerated file manager in Rust, primarily targeting Windows and macOS while leaving `crates/rf-linux` as early scaffolding.

This fork (`TheHamiX/rustyfiles`) brings the **full `rf-app` GPUI desktop experience natively to Linux (Wayland)** and replaces the baseline POSIX file operations in `rf-linux` with a zero-allocation, syscall-minimal **Linux Turbo Engine** — keeping Windows and macOS code paths untouched behind `cfg` attributes.

---

## Linux NVMe Benchmarks

Measured on **Fedora Linux 45 (Workstation Edition)** (`7.3.8-300.fc45.x86_64`), **11th Gen Intel Core i5-1145G7 (8 threads)**, **15 GiB RAM**, **NVMe `ext4`** (`/var/tmp`), using the built-in reproducible benchmark suite ([`crates/rf-linux/tests/turbo_bench.rs`](crates/rf-linux/tests/turbo_bench.rs)).  
Every number below is the **median of 3 runs** (`--profile fast`):

| Operation | Workload | Baseline (`rf-linux` initial) | Linux Turbo (`HEAD`) | Speedup / Throughput |
|---|---|--:|--:|--:|
| **Directory Listing** (`list_dir_100k`) | 100,000 files in one folder | `104.59 ms` | **`52.60 ms`** *(best `46.4 ms`)* | **~2.0× faster** (~1.90M–2.15M entries/s) |
| **Small-File Copy** (`copy_10k_small`) | 10 subdirs × 1,000 × 4 KiB files (40 MiB) | `32,395.29 ms` (`309 files/s`) | **`202.12 ms`** (`49,477 files/s`) | **160.3× faster** |
| **Large-File Copy** (`copy_256m_large`) | Single 256 MiB binary file | `629.13 ms` (`406.9 MB/s`) | **`50.67 ms`** (`5,052.6 MB/s`) | **12.4× faster** |
| **Bulk Permanent Delete** (`delete_20k_bulk`) | 20 subdirs × 1,000 files | `120.76 ms` (`165k files/s`) | **`33.12 ms`** (`604k files/s`) | **3.65× faster** |
| **Folder Size Walk** (`foldersize_20k`) | 200 subdirs × 100 files | `16.30 ms` (`1.23M files/s`) | **`4.52 ms`** (`4.43M files/s`) | **3.61× faster** |
| **Recursive Search** (`search_20k`) | 200 subdirs × 100 files, 50 matches | *stub (`0` hits)* | **`1.43 ms`** (`50/50` hits) | **13.95M entries/s** |

Reproduce on your own machine:

```bash
cargo test --profile fast -p rf-linux --test turbo_bench -- --ignored --nocapture
```

---

## Architecture & Turbo Engine

```mermaid
flowchart LR
  UI["rf-app (GPUI on Wayland / Vulkan)"] -->|"Never blocks UI thread"| BG["Background Executors & Rayon Pool"]
  BG -->|"Directory Listing & Sizes"| FASTIO["DirentArena + getdents64 + Parallel statx"]
  BG -->|"Copy / Move"| COPY["FICLONE CoW -> copy_file_range -> openat Workers"]
  BG -->|"Delete & Trash"| DEL["fd-relative unlinkat Pool / freedesktop Trash"]
  BG -->|"Instant Search"| SEARCH["Parallel getdents64 + In-Memory Name Indexer"]
```

### Key Optimizations in `crates/rf-linux`

- **Zero-Allocation Directory Scanning (`fastio.rs`)**: Uses raw `getdents64` syscalls backed by a reusable `DirentArena` (128 KiB buffer, `DT_*` type extraction without extra allocations) paired with parallel `statx` calls for metadata and recursive `foldersize` walks.
- **Kernel-Path Copy Engine (`ops.rs`)**:
  1. Attempts `ioctl(FICLONE)` first for instant Copy-on-Write reflinks on Btrfs/XFS.
  2. Falls back to in-kernel `copy_file_range` (avoiding user-space buffer copies) with `fadvise(SEQUENTIAL)`.
  3. Uses directory-fd-relative `openat` + parallel worker pools for small files, eliminating per-file `fsync`/`sync_all()` stalls and redundant path lookups.
- **Parallel Bulk Delete & Trash (`ops.rs`, `platform.rs`)**: Directory-fd-relative parallel `unlinkat` for permanent deletion, plus full freedesktop.org Trash specification support (`~/.local/share/Trash/{files,info}`).
- **Parallel Search & Name Indexer (`search_fast.rs`)**: Multi-threaded `getdents64` directory traversal paired with a fast in-memory filename indexer for interactive search.

---

## Native Linux Desktop Integration

- **Zero-Warning Wayland Startup & System Fonts**: Resolves native distro UI and monospace fonts via `fontconfig` (`fc-match`) + GPUI font system enumeration (`crates/rf-app/src/settings.rs`), syncs `gpui_kit::base::Theme` typography tokens, and cleanly suppresses the hardcoded upstream `.SystemUIFont` / `DejaVu Sans Mono` startup probes (`crates/rf-app/src/logfile.rs`) while preserving all real font/application warnings and errors.
- **Wayland Clipboard**: Copy/paste text, file lists, and images seamlessly via `wl-copy` / `wl-paste` (`crates/rf-linux/src/platform.rs`).
- **Desktop Launch, Open-With & Terminal**: `xdg-open`, custom `openrules::open_in` / `openwith::invoke`, automatic native terminal detection (`ptyxis`, `kgx`, `gnome-terminal`, `konsole`, `kitty`, `alacritty`, etc.), and user-level font installation (`~/.local/share/fonts` + `fc-cache`).
- **Rich Previews**: Hardware-friendly image decoding, animated GIF playback, lossless EXIF/user image rotation, and fast multi-page PDF previews via `pdfinfo` + `pdftoppm`.

---

## Install or Build on Linux

### Option A: Prebuilt AppImage (`x86_64`)

Download the latest single-file AppImage from [GitHub Releases](https://github.com/TheHamiX/rustyfiles/releases/latest) (direct download: [`rustyfiles-1.3.0-linux-turbo.1-x86_64.AppImage`](https://github.com/TheHamiX/rustyfiles/releases/download/v1.3.0-linux-turbo.1/rustyfiles-1.3.0-linux-turbo.1-x86_64.AppImage)):

```bash
curl -fL -o ~/Applications/rustyfiles.AppImage \
  https://github.com/TheHamiX/rustyfiles/releases/download/v1.3.0-linux-turbo.1/rustyfiles-1.3.0-linux-turbo.1-x86_64.AppImage
chmod +x ~/Applications/rustyfiles.AppImage
~/Applications/rustyfiles.AppImage ~
```

### Option B: Build & Install from Source (including local AppImage)

#### 1. System Dependencies

**Fedora Workstation (42–45+):**

```bash
sudo dnf install -y \
  pkgconf-pkg-config \
  fontconfig-devel \
  freetype-devel \
  libxcb-devel \
  libxkbcommon-devel \
  libxkbcommon-x11-devel \
  openssl-devel \
  vulkan-loader \
  wl-clipboard \
  poppler-utils \
  xdg-utils
```

<details>
<summary>Ubuntu / Debian & Arch Linux equivalents</summary>

- **Ubuntu / Debian:** `pkg-config libfontconfig1-dev libfreetype6-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libssl-dev libvulkan1 wl-clipboard poppler-utils xdg-utils`
- **Arch Linux:** `pkgconf fontconfig freetype2 libxcb libxkbcommon libxkbcommon-x11 openssl vulkan-icd-loader wl-clipboard poppler xdg-utils`

</details>

#### 2. Clone & Build

Requires a recent stable Rust toolchain (`rustup`).

```bash
git clone https://github.com/TheHamiX/rustyfiles.git
cd rustyfiles

# Fast optimized build (great for daily builds & testing)
cargo build --profile fast -p rf-app --bin rustyfiles

# Full release build
cargo build --release -p rf-app --bin rustyfiles

# Build a standalone x86_64 AppImage and install it to ~/Applications, ~/.local/bin, and app menu
./scripts/build-appimage.sh --install
```

#### 3. Run Safely

Launch with an isolated config directory when testing so your main settings stay clean:

```bash
RUSTYFILES_CONFIG_DIR=/tmp/rf-test RUSTYFILES_MULTI_INSTANCE=1 ./target/fast/rustyfiles ~
```

Or run the release binary directly:

```bash
./target/release/rustyfiles ~
```

#### 4. Run Tests & Benchmarks

```bash
# Core, Archive, and Linux backend unit tests (721 tests pass on Linux)
cargo test -p rf-linux -p rf-core -p rf-archive

# NVMe Linux Turbo benchmarks
cargo test --profile fast -p rf-linux --test turbo_bench -- --ignored --nocapture
```

---

## Workspace Structure

| Crate | Purpose |
|---|---|
| [`crates/rf-app`](crates/rf-app) | GPUI desktop interface, tabs, dual panes, preview, settings, DirectLook |
| [`crates/rf-linux`](crates/rf-linux) | Native Linux platform & Turbo I/O backend (`getdents64`, `statx`, `FICLONE`, `copy_file_range`, `unlinkat`, parallel search, Wayland desktop hooks) |
| [`crates/rf-core`](crates/rf-core) | Shared cross-platform core models, thumbnails, text loading, sorting |
| [`crates/rf-archive`](crates/rf-archive) | Archive browsing and extraction (ZIP, 7z, TAR, RAR via `rarchive`, ISO/UDF) |
| [`crates/rf-convert`](crates/rf-convert) | Built-in format conversion engine (images, audio, video, documents) |
| [`crates/rf-nearby`](crates/rf-nearby) | Local network peer discovery and transfer |
| [`crates/rf-win`](crates/rf-win) | Original Windows platform backend (untouched behind `cfg(windows)`) |

---

## Upstream & License

- **Upstream project:** [`gelenmedya/rustyfiles`](https://github.com/gelenmedya/rustyfiles) — huge thanks to the upstream author and contributors for creating `rustyfiles` and open-sourcing it.
- **UI Framework:** Built with [GPUI](https://gpui.rs) and [gpui-kit](https://github.com/longbridge/gpui-kit).
- **License:** MIT License — see [`LICENSE`](LICENSE).
