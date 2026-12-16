// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

//! Linux platform layer for TurboFiles.
//!
//! This crate is compiled as an empty stub on non-Linux targets so that
//! `cargo test --workspace` on Windows and macOS pays zero cost and pulls no
//! Unix-only dependencies.

#![cfg(target_os = "linux")]

mod ops;
pub mod collate;
mod devices;
pub(crate) mod fastio;
mod inotify;
pub mod lockers;
pub mod platform;
pub(crate) mod search_fast;
mod stubs;
mod thumbnails;

pub use platform::*;
pub use stubs::*;

pub use platform::drives::{Drive, DriveKind, list_drives};
pub use platform::known::{KnownFolder, known_folders};
pub use platform::listing::{ListError, list_dir, stat_entry};

/// Whether `program` is in a folder of $PATH (the desktop's helpers, such as notify-send, are optional).
pub(crate) fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// Starts `cmd` detached from stdio and reaps it on a background thread so finished children leave no zombies.
pub(crate) fn spawn_detached(mut cmd: std::process::Command, label: &str) -> anyhow::Result<()> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("{label}: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn has_subfolder(dir: &std::path::Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    let fd = fastio::open_dir_fd(dir).ok()?;
    let mut found = false;
    let _ = fastio::for_each_dirent_fd(fd.as_raw_fd(), &mut |name, d_type| {
        let is_dir = match d_type {
            libc::DT_DIR => true,
            libc::DT_UNKNOWN => fastio::statx_at(fd.as_raw_fd(), name, false, libc::STATX_TYPE)
                .is_ok_and(|s| (s.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR),
            _ => false,
        };
        if is_dir {
            found = true;
            return false;
        }
        true
    });
    Some(found)
}

pub fn explorer_age_ms() -> Option<u64> {
    None
}

/// Milliseconds since process start (used by `RUSTYFILES_TRACE_START`).
pub fn process_age_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockers_reject_invalid_and_protected_pids() {
        let forbidden = [
            0u32,
            1,
            std::process::id(),
            (i32::MAX as u32).saturating_add(1),
            u32::MAX,
        ];
        for pid in forbidden {
            let locker = lockers::Locker { pid, name: "test".into() };
            assert!(!lockers::can_close(&locker), "can_close should reject pid {pid}");
            assert_eq!(lockers::ask_to_close(pid), 0, "ask_to_close should reject pid {pid}");
            assert!(lockers::end(pid).is_err(), "end should reject pid {pid}");
            assert!(!lockers::running(pid), "running should reject pid {pid}");
        }
    }

    #[test]
    fn rename_no_replace_is_atomic_and_preserves_existing() {
        let base = std::env::temp_dir().join(format!("rf-linux-rename-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let src = base.join("src.txt");
        let dst = base.join("dst.txt");
        let fresh = base.join("fresh.txt");
        let broken_link = base.join("broken_link");

        std::fs::write(&src, b"source").unwrap();
        std::fs::write(&dst, b"existing").unwrap();

        // Must fail with AlreadyExists and keep both files untouched.
        let err = fileops::rename_no_replace(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&src).unwrap(), b"source");
        assert_eq!(std::fs::read(&dst).unwrap(), b"existing");

        // Must also fail on a dangling symlink (unlike Path::exists()).
        std::os::unix::fs::symlink(base.join("nonexistent-target"), &broken_link).unwrap();
        let err = fileops::rename_no_replace(&src, &broken_link).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(src.exists());

        // Must succeed when destination does not exist.
        fileops::rename_no_replace(&src, &fresh).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&fresh).unwrap(), b"source");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn default_fm_off_removes_only_our_name() {
        let ours = "[Default Applications]\ninode/directory=turbofiles.desktop\ntext/plain=nvim.desktop\n";
        assert_eq!(default_fm::without_us(ours), "[Default Applications]\ntext/plain=nvim.desktop\n");
        let shared = "[Default Applications]\ninode/directory=turbofiles.desktop;thunar.desktop;\n";
        assert_eq!(default_fm::without_us(shared), "[Default Applications]\ninode/directory=thunar.desktop;\n");
        let other = "[Default Applications]\ninode/directory=thunar.desktop\n";
        assert_eq!(default_fm::without_us(other), other);
        let entry = default_fm::entry_text("/usr/bin/turbofiles");
        assert!(entry.contains("Name=TurboFiles") && entry.contains("MimeType=inode/directory;") && entry.contains("Exec=\"/usr/bin/turbofiles\" %U"));
        let auto = platform::dialogs::autostart_entry_text(std::path::Path::new("/home/user/Applications/TurboFiles.AppImage"));
        assert!(auto.contains("X-GNOME-Autostart-enabled=true") && auto.contains("--background"));
    }
}
