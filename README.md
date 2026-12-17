<div align="center">

# TurboFiles

**High-performance native Linux (Wayland / GPUI) file manager by [@TheHamiX](https://github.com/TheHamiX).**  
Tabs, dual panes, archives as folders, Quick Look-style previews, and a kernel-accelerated Linux I/O engine that never freezes the UI.

<p>
  <a href="https://github.com/TheHamiX/TurboFiles/releases/latest"><img alt="Download AppImage (x86_64)" src="https://img.shields.io/badge/Download_AppImage-x86__64-ff6a1a?style=for-the-badge&logo=linux&logoColor=white"></a>
  <a href="https://github.com/TheHamiX/TurboFiles"><img alt="Wayland / GPUI Native" src="https://img.shields.io/badge/Wayland_%2F_GPUI-Native-232326?style=for-the-badge&logo=wayland&logoColor=white"></a>
  <img alt="Rust 2024" src="https://img.shields.io/badge/Rust-100%25_Native-232326?style=for-the-badge&logo=rust&logoColor=white">
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=for-the-badge"></a>
  <a href="https://github.com/gelenmedya/rustyfiles"><img alt="Based on rustyfiles (MIT)" src="https://img.shields.io/badge/Based_on-rustyfiles_(MIT)-3d3d44?style=for-the-badge&logo=github&logoColor=white"></a>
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

## About TurboFiles

**TurboFiles** is a GPLv3-licensed Linux desktop file manager forked from [`gelenmedya/rustyfiles`](https://github.com/gelenmedya/rustyfiles) and re-engineered for Linux:

- **Native GPUI Wayland Desktop App:** Compiled natively for Linux with Wayland `app_id` integration (`turbofiles`), zero-warning startup, native `fontconfig` UI & monospace font resolution, `~/.config/turbofiles` settings isolation, and GNOME `.desktop` integration.
- **100% Linux-Native GUI & Desktop Hooks:** Interactive POSIX `chmod` permissions editor (`rwx` / octal + symlink targets) in Properties, real POSIX symbolic links (`Link to ...`) in context menus, `trash:///` URI support, XDG Autostart (`~/.config/turbofiles.desktop`), `xdg-mime` default file manager registration, and clean Linux-focused Settings with Windows-only panels removed.
- **Linux Turbo I/O Engine (`crates/rf-linux`):** Replaces baseline POSIX calls with zero-allocation `getdents64` + `DirentArena`, parallel `statx`, `FICLONE` CoW reflinks, in-kernel `copy_file_range`, directory-fd-relative `openat` / `unlinkat` worker pools, and parallel name indexing.

---

## Linux NVMe Benchmarks

Measured on **Fedora Linux 45 (Workstation Edition)** (`7.3.8-300.fc45.x86_64`), **11th Gen Intel Core i5-1145G7 (8 threads)**, **15 GiB RAM**, **NVMe `ext4`** (`/var/tmp`), using the built-in reproducible benchmark suite ([`crates/rf-linux/tests/turbo_bench.rs`](crates/rf-linux/tests/turbo_bench.rs)).  
Every number below is the **median of 3 runs** (`--profile fast`):

| Operation | Workload | Baseline (`rf-linux` initial) | TurboFiles (`HEAD`) | Speedup / Throughput |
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

- **Zero-Warning Wayland Startup & System Fonts**: Resolves native distro UI and monospace fonts via `fontconfig` (`fc-match`) + GPUI font system enumeration (`crates/rf-app/src/settings.rs`), syncs `gpui_kit::base::Theme` typography tokens, and suppresses only the hardcoded upstream `.SystemUIFont` / `DejaVu Sans Mono` startup probes (`crates/rf-app/src/logfile.rs`) while preserving all real font/application warnings and errors.
- **Wayland Clipboard**: Copy/paste text, file lists, and images seamlessly via `wl-copy` / `wl-paste` (`crates/rf-linux/src/platform.rs`).
- **Desktop Launch, Open-With & Terminal**: `xdg-open`, custom `openrules::open_in` / `openwith::invoke`, automatic native terminal detection (`ptyxis`, `kgx`, `gnome-terminal`, `konsole`, `kitty`, `alacritty`, etc.), and user-level font installation (`~/.local/share/fonts` + `fc-cache`).
- **Rich Previews**: Image decoding, animated GIF playback, image rotation, and multi-page PDF previews via `pdfinfo` + `pdftoppm`.

---

## Install or Build on Linux

### Option A: Prebuilt AppImage (`x86_64`)

Download the latest single-file AppImage from [GitHub Releases](https://github.com/TheHamiX/TurboFiles/releases/latest) (direct download: [`TurboFiles-1.3.0-turbo.2-x86_64.AppImage`](https://github.com/TheHamiX/TurboFiles/releases/download/v1.3.0-turbo.2/TurboFiles-1.3.0-turbo.2-x86_64.AppImage)):

```bash
mkdir -p ~/Applications
curl -fL -o ~/Applications/TurboFiles.AppImage \
  https://github.com/TheHamiX/TurboFiles/releases/download/v1.3.0-turbo.2/TurboFiles-1.3.0-turbo.2-x86_64.AppImage
chmod +x ~/Applications/TurboFiles.AppImage
~/Applications/TurboFiles.AppImage ~
```

### Option B: Build & Install from Source (including AppImage)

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

#### 2. Clone, Build & Install

Requires a recent stable Rust toolchain (`rustup`).

```bash
git clone https://github.com/TheHamiX/TurboFiles.git
cd TurboFiles

# Fast optimized build (great for daily builds & testing)
cargo build --profile fast -p rf-app --bin rustyfiles

# Build release x86_64 AppImage and install ~/Applications/TurboFiles.AppImage,
# ~/.local/bin/turbofiles, icons, and GNOME .desktop launcher:
./scripts/build-appimage.sh --install
```

#### 3. Run Safely

Launch with an isolated config directory when testing so your main `~/.config/turbofiles` settings stay untouched:

```bash
TURBOFILES_CONFIG_DIR=/tmp/tf-test RUSTYFILES_MULTI_INSTANCE=1 turbofiles ~
```

#### 4. Run Tests & Benchmarks

```bash
# Core, Archive, and Linux backend unit tests (721 tests pass on Linux)
cargo test -p rf-linux -p rf-core -p rf-archive

# NVMe Linux Turbo benchmarks
cargo test --profile fast -p rf-linux --test turbo_bench -- --ignored --nocapture
```

---

## RusFiles v2.2 (Native GTK4 + Libadwaita Edition)

In addition to the GPUI frontend (`TurboFiles`), this repository includes **RusFiles** ([`crates/tf-gnome`](crates/tf-gnome)) — a **5.6 MB** pure-GNOME / Fedora Workstation redesign written in **Rust + GTK4 + Libadwaita**, directly powered by `rf-linux` and `rf-archive`:

- **Modern GNOME 46+ UI & Persistent Customization:** `adw::NavigationSplitView` sidebar (**Places**, persistent **Bookmarks** `Ctrl+D`, and live **Devices & Mounts** storage bars), **System / Light / Dark** appearance switcher, full-color Adwaita desktop icons, natural human filename sorting (`file2` < `file10`), clickable sortable column headers (`Name`, `Type`, `Size`, `Modified`), rounded grid cards with **live icon zoom** (`Ctrl++` / `Ctrl+-` / `Ctrl+0`), active split-pane accent indicator (`F3`), and `~/.config/turbofiles/rusfiles.json` state persistence.
- **Async Thumbnails, Quick Look & Live Inspector:** Multi-threaded off-thread image thumbnail cache (`4` worker threads, bounded LRU), instant **`Space` Quick Look** preview dialog (images, monospace code/text, archives, folder sizes), and toggleable **`F4` Live Inspector** sidebar with recursive folder size calculation (`rf_linux::foldersize`) and one-click **SHA-256 / MD5 / CRC32** checksum verification.
- **Always Current & Configurable:** Live inotify folder monitoring refreshes the view automatically when files change on disk, and the **Preferences** dialog (`Ctrl+,`) controls theme, view mode, icon size, hidden files, and the Live Inspector. A custom app icon, **Open With…** picker for any file, and **Reopen Closed Tab** (`Ctrl+Shift+T`) complete the desktop experience.
- **Power Tools Beyond Stock Nautilus:** **Compress to Archive…** (`.zip`, `.tar.zst`, `.tar.gz`, `.7z`, `.tar`), **Bulk Rename…** (`Ctrl+M` / multi-select `F2` with Find/Replace, Prefix/Suffix, numbering, case modes & live preview), **Disk Usage Analyzer** (`LevelBar` subfolder breakdown), **Instant Quick Filter** (`Ctrl+I`), **Parallel `getdents64` Search** (`Ctrl+F`), **New Empty File** (`Ctrl+Alt+N`), **Duplicate** (`Ctrl+Shift+D`), **Copy Path** (`Ctrl+Shift+C`), **Undo** (`Ctrl+Z`), interactive POSIX `chmod` Properties, and **Keyboard Shortcuts (`F1` / `Ctrl+?`)**.

### Build & Install RusFiles (Fedora 45+)

```bash
sudo dnf install -y gtk4-devel libadwaita-devel
cargo test -p tf-gnome
cargo build --release -p tf-gnome --bin rusfiles
install -m 0755 target/release/rusfiles ~/.local/bin/rusfiles
install -m 0644 packaging/linux/io.github.thehamix.RusFiles.desktop ~/.local/share/applications/
update-desktop-database ~/.local/share/applications
rusfiles ~
```

---

## Workspace Structure

| Crate | Purpose |
|---|---|
| [`crates/tf-gnome`](crates/tf-gnome) | **RusFiles**: 100% native GNOME (GTK4 + Libadwaita) file manager on `rf-linux` & `rf-archive` |
| [`crates/rf-app`](crates/rf-app) | **TurboFiles**: GPUI desktop interface, tabs, dual panes, preview, settings, DirectLook |
| [`crates/rf-linux`](crates/rf-linux) | Native Linux platform & Turbo I/O backend (`getdents64`, `statx`, `FICLONE`, `copy_file_range`, `unlinkat`, parallel search, Wayland desktop hooks) |
| [`crates/rf-core`](crates/rf-core) | Shared cross-platform core models, thumbnails, text loading, sorting |
| [`crates/rf-archive`](crates/rf-archive) | Archive browsing and extraction (ZIP, 7z, TAR, RAR via `rarchive`, ISO/UDF) |
| [`crates/rf-convert`](crates/rf-convert) | Built-in format conversion engine (images, audio, video, documents) |
| [`crates/rf-nearby`](crates/rf-nearby) | Local network peer discovery and transfer |
| [`crates/rf-win`](crates/rf-win) | Original Windows platform backend (untouched behind `cfg(windows)`) |

---

## License & Upstream Attribution

- **TurboFiles** (`Copyright (C) 2026 TheHamiX`) and all Linux Turbo additions and modifications (`crates/rf-linux/`, Wayland/GPUI port, AppImage tooling, and TurboFiles branding) are licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`) — see [`LICENSE`](LICENSE).
- **Upstream project:** Based on [`gelenmedya/rustyfiles`](https://github.com/gelenmedya/rustyfiles) (`Copyright (c) 2026 Özer Güzel (gelenmedya)`), whose unmodified upstream code remains available under the **MIT License** — see [`LICENSE-UPSTREAM-MIT`](LICENSE-UPSTREAM-MIT).
- **UI Framework:** Built with [GPUI](https://gpui.rs) and [gpui-kit](https://github.com/longbridge/gpui-kit).

---

<h3 align="center">☕ Support my work</h3>

<p align="center">
  If you find this project useful, you can support me with crypto. Thank you!
</p>

<p align="center">
  <b>USDT (TRC20) — Tron</b><br/>
  <code>TLtZ3MzfBxE9eE9C9XafMjArRSZ7jjrbCK</code>
</p>

<p align="center">
  <b>USDT (BEP20) — BNB Smart Chain</b><br/>
  <code>0xAA1Ecc4985f8b5060116E1438014B3fe4640d3Be</code>
</p>

<p align="center">
  <b>USDT (ERC20) — Ethereum</b><br/>
  <code>0xAA1Ecc4985f8b5060116E1438014B3fe4640d3Be</code>
</p>
