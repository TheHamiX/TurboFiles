// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

//! Low-level Linux fast I/O primitives (`getdents64`, `statx`, `FICLONE`, `copy_file_range`, `unlinkat`).

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

use rf_core::{Entry, EntryKind, attrs};

const DIRENT_BUF_LEN: usize = 256 * 1024;
const COPY_BUF_LEN: usize = 256 * 1024;
const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;

pub(crate) const STATX_LIST_MASK: u32 =
    libc::STATX_TYPE | libc::STATX_MODE | libc::STATX_SIZE | libc::STATX_MTIME | libc::STATX_BTIME;
pub(crate) const STATX_COPY_MASK: u32 =
    libc::STATX_TYPE | libc::STATX_MODE | libc::STATX_SIZE | libc::STATX_ATIME | libc::STATX_MTIME;
pub(crate) const STATX_SIZE_MASK: u32 = libc::STATX_TYPE | libc::STATX_SIZE | libc::STATX_BLOCKS;

thread_local! {
    static COPY_SCRATCH: RefCell<Vec<u8>> = RefCell::new(vec![0u8; COPY_BUF_LEN]);
    static DIRENT_SCRATCH: RefCell<Vec<u8>> = RefCell::new(vec![0u8; DIRENT_BUF_LEN]);
}

pub(crate) fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))
}

pub(crate) fn open_dir_fd(path: &Path) -> io::Result<OwnedFd> {
    let c_path = path_to_cstring(path)?;
    open_dir_at(libc::AT_FDCWD, &c_path)
}

pub(crate) fn open_dir_at(dir_fd: RawFd, name: &CStr) -> io::Result<OwnedFd> {
    loop {
        let fd = unsafe {
            libc::openat(
                dir_fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

pub(crate) fn open_dir_nofollow_path(path: &Path) -> io::Result<OwnedFd> {
    let c_path = path_to_cstring(path)?;
    open_dir_nofollow_at(libc::AT_FDCWD, &c_path)
}

pub(crate) fn open_dir_nofollow_at(dir_fd: RawFd, name: &CStr) -> io::Result<OwnedFd> {
    loop {
        let fd = unsafe {
            libc::openat(
                dir_fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Streams raw directory entries from an already-open directory fd using `getdents64`
/// with a thread-local 256 KiB kernel buffer. Returning `false` from `f` stops enumeration early.
pub(crate) fn for_each_dirent_fd(fd: RawFd, f: &mut dyn FnMut(&CStr, u8) -> bool) -> io::Result<()> {
    DIRENT_SCRATCH.with(|cell| {
        let mut borrowed = cell.try_borrow_mut().ok();
        let mut fallback;
        let buf: &mut [u8] = match borrowed.as_deref_mut() {
            Some(b) => b.as_mut_slice(),
            None => {
                fallback = vec![0u8; 32 * 1024];
                fallback.as_mut_slice()
            }
        };
        let reclen_off = std::mem::offset_of!(libc::dirent64, d_reclen);
        let dtype_off = std::mem::offset_of!(libc::dirent64, d_type);
        let dname_off = std::mem::offset_of!(libc::dirent64, d_name);

        loop {
            let nread = unsafe { libc::syscall(libc::SYS_getdents64, fd, buf.as_mut_ptr(), buf.len()) };
            if nread < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if nread == 0 {
                return Ok(());
            }
            let nread = nread as usize;
            let mut pos = 0usize;
            while pos < nread {
                let base = unsafe { buf.as_ptr().add(pos) };
                let reclen = unsafe { ptr::read_unaligned(base.add(reclen_off) as *const u16) } as usize;
                if reclen == 0 || pos + reclen > nread {
                    break;
                }
                let d_type = unsafe { *base.add(dtype_off) };
                let name_ptr = unsafe { base.add(dname_off) as *const libc::c_char };
                let c_name = unsafe { CStr::from_ptr(name_ptr) };
                let bytes = c_name.to_bytes();
                if bytes != b"." && bytes != b".." && !f(c_name, d_type) {
                    return Ok(());
                }
                pos += reclen;
            }
        }
    })
}

pub(crate) fn open_file_at(dir_fd: RawFd, name: &CStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<OwnedFd> {
    loop {
        let fd = unsafe { libc::openat(dir_fd, name.as_ptr(), flags, mode as libc::c_uint) };
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

pub(crate) fn statx_fd(fd: RawFd, mask: u32) -> io::Result<libc::statx> {
    let mut stx = MaybeUninit::<libc::statx>::zeroed();
    let flags = libc::AT_EMPTY_PATH | libc::AT_STATX_SYNC_AS_STAT;
    let rc = unsafe { libc::statx(fd, c"".as_ptr(), flags, mask, stx.as_mut_ptr()) };
    if rc == 0 {
        Ok(unsafe { stx.assume_init() })
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Contiguous zero-copy arena of NUL-terminated filenames and `d_type` read from `getdents64`.
pub(crate) struct DirentArena {
    buf: Vec<u8>,
    entries: Vec<(u32, u16, u8)>,
}

impl DirentArena {
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn get(&self, i: usize) -> (&CStr, u8) {
        let (off, len, d_type) = self.entries[i];
        let start = off as usize;
        let slice = &self.buf[start..start + len as usize];
        // SAFETY: every appended slice came directly from `CStr::to_bytes_with_nul()`.
        let c_name = unsafe { CStr::from_bytes_with_nul_unchecked(slice) };
        (c_name, d_type)
    }
}

/// Reads all entries in `fd` into a single contiguous `DirentArena` using the thread-local
/// 256 KiB kernel buffer (avoiding per-entry `CString` heap allocations). Returns `Ok(None)` if cancelled.
pub(crate) fn read_dir_arena(fd: RawFd, cancel: &dyn Fn() -> bool) -> io::Result<Option<DirentArena>> {
    if cancel() {
        return Ok(None);
    }
    let mut arena = DirentArena {
        buf: Vec::new(),
        entries: Vec::new(),
    };
    let mut cancelled = false;
    for_each_dirent_fd(fd, &mut |c_name, d_type| {
        let with_nul = c_name.to_bytes_with_nul();
        let Ok(off) = u32::try_from(arena.buf.len()) else { return false };
        let Ok(len) = u16::try_from(with_nul.len()) else { return true };
        arena.buf.extend_from_slice(with_nul);
        arena.entries.push((off, len, d_type));
        if arena.entries.len() & 1023 == 0 && cancel() {
            cancelled = true;
            return false;
        }
        true
    })?;
    if cancelled || cancel() {
        Ok(None)
    } else {
        Ok(Some(arena))
    }
}

pub(crate) fn statx_at(dir_fd: RawFd, name: &CStr, follow_symlinks: bool, mask: u32) -> io::Result<libc::statx> {
    let mut stx = MaybeUninit::<libc::statx>::zeroed();
    let flags = libc::AT_STATX_SYNC_AS_STAT | if follow_symlinks { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    let rc = unsafe { libc::statx(dir_fd, name.as_ptr(), flags, mask, stx.as_mut_ptr()) };
    if rc == 0 {
        Ok(unsafe { stx.assume_init() })
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn entry_from_statx(name: &str, stx: &libc::statx, is_link: bool) -> Entry {
    let is_dir = (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR;
    let kind = if is_dir { EntryKind::Dir } else { EntryKind::File };
    let to_ms = |ts: libc::statx_timestamp| -> i64 {
        if ts.tv_sec < 0 {
            0
        } else {
            ts.tv_sec.saturating_mul(1000).saturating_add((ts.tv_nsec as i64) / 1_000_000)
        }
    };
    let modified = if (stx.stx_mask & libc::STATX_MTIME) != 0 { to_ms(stx.stx_mtime) } else { 0 };
    let created = if (stx.stx_mask & libc::STATX_BTIME) != 0 { to_ms(stx.stx_btime) } else { 0 };
    let mut a = 0u32;
    if is_dir {
        a |= attrs::DIRECTORY;
    }
    if name.starts_with('.') {
        a |= attrs::HIDDEN;
    }
    if (stx.stx_mode & 0o222) == 0 {
        a |= attrs::READONLY;
    }
    if is_link {
        a |= attrs::REPARSE_POINT;
    }
    let mut e = Entry::new(name, kind, if is_dir { 0 } else { stx.stx_size }, modified, created, a);
    e.link = is_link;
    e
}

pub(crate) fn statx_entry_at(dir_fd: RawFd, c_name: &CStr, d_type: u8) -> io::Result<Entry> {
    let name_cow = c_name.to_string_lossy();
    let name = name_cow.as_ref();
    if d_type == libc::DT_LNK {
        let stx = statx_at(dir_fd, c_name, true, STATX_LIST_MASK)
            .or_else(|_| statx_at(dir_fd, c_name, false, STATX_LIST_MASK))?;
        return Ok(entry_from_statx(name, &stx, true));
    }
    if d_type == libc::DT_UNKNOWN {
        let lstat = statx_at(dir_fd, c_name, false, STATX_LIST_MASK)?;
        if (lstat.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFLNK {
            let followed = statx_at(dir_fd, c_name, true, STATX_LIST_MASK).unwrap_or(lstat);
            return Ok(entry_from_statx(name, &followed, true));
        }
        return Ok(entry_from_statx(name, &lstat, false));
    }
    let stx = statx_at(dir_fd, c_name, false, STATX_LIST_MASK)?;
    Ok(entry_from_statx(name, &stx, false))
}

pub(crate) fn apply_fd_meta(dst_fd: RawFd, stx: &libc::statx) {
    unsafe {
        let _ = libc::fchmod(dst_fd, (stx.stx_mode as libc::mode_t) & 0o7777);
        let atime = if (stx.stx_mask & libc::STATX_ATIME) != 0 {
            libc::timespec {
                tv_sec: stx.stx_atime.tv_sec as libc::time_t,
                tv_nsec: stx.stx_atime.tv_nsec as libc::c_long,
            }
        } else {
            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }
        };
        let mtime = if (stx.stx_mask & libc::STATX_MTIME) != 0 {
            libc::timespec {
                tv_sec: stx.stx_mtime.tv_sec as libc::time_t,
                tv_nsec: stx.stx_mtime.tv_nsec as libc::c_long,
            }
        } else {
            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }
        };
        let times = [atime, mtime];
        let _ = libc::futimens(dst_fd, times.as_ptr());
    }
}

/// Copies all bytes from `src_fd` to `dst_fd` using `FICLONE` (instant CoW reflink when supported
/// and unthrottled), `copy_file_range` (in-kernel zero-copy), or a thread-local 256 KiB read/write
/// fallback. Returns `Ok(false)` when `cancelled()` triggers before completion.
pub(crate) fn fast_copy_fd(
    src_fd: RawFd,
    dst_fd: RawFd,
    len: u64,
    limit_bps: u64,
    on_bytes: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
) -> io::Result<bool> {
    if cancelled() {
        return Ok(false);
    }
    if len == 0 {
        return Ok(true);
    }
    if limit_bps == 0 {
        let rc = unsafe { libc::ioctl(dst_fd, FICLONE, src_fd) };
        if rc == 0 {
            on_bytes(len);
            return Ok(true);
        }
    }

    let chunk = if limit_bps > 0 {
        (limit_bps / 8).clamp(64 * 1024, 4 * 1024 * 1024) as usize
    } else {
        64 * 1024 * 1024
    };
    let started = Instant::now();
    let mut copied: u64 = 0;

    loop {
        if cancelled() {
            return Ok(false);
        }
        let n = unsafe { libc::copy_file_range(src_fd, ptr::null_mut(), dst_fd, ptr::null_mut(), chunk, 0) };
        if n == 0 {
            return Ok(true);
        }
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if copied == 0
                && matches!(
                    err.raw_os_error(),
                    Some(libc::EXDEV | libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
                )
            {
                break;
            }
            return Err(err);
        }
        let n = n as u64;
        copied += n;
        on_bytes(n);
        if limit_bps > 0 {
            let should = Duration::from_secs_f64(copied as f64 / limit_bps as f64);
            if let Some(wait) = should.checked_sub(started.elapsed()) {
                std::thread::sleep(wait);
            }
        }
    }

    COPY_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        loop {
            if cancelled() {
                return Ok(false);
            }
            let n = loop {
                let r = unsafe { libc::read(src_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if r >= 0 {
                    break r as usize;
                }
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            };
            if n == 0 {
                return Ok(true);
            }
            let mut off = 0usize;
            while off < n {
                let w = unsafe { libc::write(dst_fd, buf[off..n].as_ptr() as *const libc::c_void, n - off) };
                if w < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                off += w as usize;
            }
            copied += n as u64;
            on_bytes(n as u64);
            if limit_bps > 0 {
                let should = Duration::from_secs_f64(copied as f64 / limit_bps as f64);
                if let Some(wait) = should.checked_sub(started.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-linux-fastio-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn getdents64_and_statx_handle_files_dirs_links_and_attrs() {
        let d = scratch("statx");
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("regular.txt"), b"hello").unwrap();
        fs::write(d.join(".hidden"), b"secret").unwrap();
        fs::write(d.join("ro.txt"), b"ro").unwrap();
        fs::set_permissions(d.join("ro.txt"), fs::Permissions::from_mode(0o444)).unwrap();
        std::os::unix::fs::symlink("regular.txt", d.join("good_link")).unwrap();
        std::os::unix::fs::symlink("missing_target", d.join("broken_link")).unwrap();

        let fd = open_dir_fd(&d).unwrap();
        let arena = read_dir_arena(fd.as_raw_fd(), &|| false).unwrap().unwrap();
        assert_eq!(arena.len(), 6);

        let mut entries = std::collections::HashMap::new();
        for i in 0..arena.len() {
            let (c_name, dtype) = arena.get(i);
            let e = statx_entry_at(fd.as_raw_fd(), c_name, dtype).unwrap();
            entries.insert(e.name.clone(), e);
        }

        assert!(entries["sub"].is_dir());
        assert_eq!(entries["regular.txt"].size, 5);
        assert!(!entries["regular.txt"].link);
        assert!(entries[".hidden"].attrs & attrs::HIDDEN != 0);
        assert!(entries["ro.txt"].attrs & attrs::READONLY != 0);
        assert!(entries["good_link"].link);
        assert_eq!(entries["good_link"].size, 5);
        assert!(entries["good_link"].attrs & attrs::REPARSE_POINT != 0);
        assert!(entries["broken_link"].link);

        let _ = fs::set_permissions(d.join("ro.txt"), fs::Permissions::from_mode(0o644));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn fast_copy_fd_copies_and_supports_cancel() {
        let d = scratch("copy");
        let src_empty = d.join("empty");
        let dst_empty = d.join("empty_out");
        fs::write(&src_empty, b"").unwrap();
        {
            let s = fs::File::open(&src_empty).unwrap();
            let t = fs::File::create(&dst_empty).unwrap();
            let mut reported = 0u64;
            assert!(fast_copy_fd(s.as_raw_fd(), t.as_raw_fd(), 0, 0, &mut |n| reported += n, &|| false).unwrap());
            assert_eq!(reported, 0);
        }
        assert_eq!(fs::read(&dst_empty).unwrap(), b"");

        let src_big = d.join("big");
        let dst_big = d.join("big_out");
        let data = vec![0x3Cu8; 3 * 1024 * 1024 + 123];
        fs::write(&src_big, &data).unwrap();
        {
            let s = fs::File::open(&src_big).unwrap();
            let t = fs::File::create(&dst_big).unwrap();
            let mut reported = 0u64;
            assert!(
                fast_copy_fd(s.as_raw_fd(), t.as_raw_fd(), data.len() as u64, 0, &mut |n| reported += n, &|| false)
                    .unwrap()
            );
            assert_eq!(reported, data.len() as u64);
        }
        assert_eq!(fs::read(&dst_big).unwrap(), data);

        let cancel = AtomicBool::new(true);
        let dst_cancel = d.join("cancel_out");
        {
            let s = fs::File::open(&src_big).unwrap();
            let t = fs::File::create(&dst_cancel).unwrap();
            let ok = fast_copy_fd(
                s.as_raw_fd(),
                t.as_raw_fd(),
                data.len() as u64,
                0,
                &mut |_| {},
                &|| cancel.load(Ordering::Relaxed),
            )
            .unwrap();
            assert!(!ok);
        }

        let _ = fs::remove_dir_all(&d);
    }
}
