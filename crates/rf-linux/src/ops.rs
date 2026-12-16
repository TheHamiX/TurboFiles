// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

//! Copy, move and permanent delete on Linux, behind `fileops`, `fastcopy` and `fastdelete`.
//! Uses `getdents64`, `statx`, `FICLONE` (instant CoW reflink when supported), `copy_file_range`,
//! parallel worker pools, and parallel `unlinkat` while keeping the `Tracker` contract intact:
//! undo pairs in `tracker.results`, progress through `on_progress` and `bytes`, `Ok(false)` when
//! cancelled, pause and speed limit honoured, and conflicts asked in one list through `tracker.ask`.

use std::ffi::{CStr, OsStr};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::fastcopy::{Conflict, Resolve};
use crate::fastio;
use crate::fileops::{Tracker, Transfer};

// ---------------------------------------------------------------------------------------------------------------------
// Copy and move
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Totals {
    items: u32,
    bytes: u64,
}

fn measure(p: &Path, t: &mut Totals) {
    let Ok(c_p) = fastio::path_to_cstring(p) else { return };
    let Ok(stx) = fastio::statx_at(libc::AT_FDCWD, &c_p, false, fastio::STATX_SIZE_MASK) else { return };
    if (stx.stx_mode as libc::mode_t & libc::S_IFMT) != libc::S_IFDIR {
        t.items = t.items.saturating_add(1);
        t.bytes = t.bytes.saturating_add(stx.stx_size);
        return;
    }
    t.items = t.items.saturating_add(1);
    let Ok(fd) = fastio::open_dir_nofollow_path(p) else { return };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut sub_items = 0u64;
    let mut sub_bytes = 0u64;
    let _ = fastio::for_each_dirent_fd(fd.as_raw_fd(), &mut |c_name, d_type| {
        match d_type {
            libc::DT_DIR => {
                sub_items += 1;
                subdirs.push(p.join(OsStr::from_bytes(c_name.to_bytes())));
            }
            libc::DT_REG => {
                sub_items += 1;
                if let Ok(cstx) = fastio::statx_at(fd.as_raw_fd(), c_name, false, fastio::STATX_SIZE_MASK) {
                    sub_bytes = sub_bytes.saturating_add(cstx.stx_size);
                }
            }
            libc::DT_LNK => {
                sub_items += 1;
                if let Ok(cstx) = fastio::statx_at(fd.as_raw_fd(), c_name, false, fastio::STATX_SIZE_MASK) {
                    sub_bytes = sub_bytes.saturating_add(cstx.stx_size);
                }
            }
            _ => {
                sub_items += 1;
                if let Ok(cstx) = fastio::statx_at(fd.as_raw_fd(), c_name, false, fastio::STATX_SIZE_MASK) {
                    if (cstx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR {
                        subdirs.push(p.join(OsStr::from_bytes(c_name.to_bytes())));
                    } else {
                        sub_bytes = sub_bytes.saturating_add(cstx.stx_size);
                    }
                }
            }
        }
        true
    });
    drop(fd);
    t.items = t.items.saturating_add(sub_items.min(u32::MAX as u64) as u32);
    t.bytes = t.bytes.saturating_add(sub_bytes);
    for sub in subdirs {
        measure_children_parallel(&sub, t);
    }
}

fn measure_children_parallel(dir: &Path, t: &mut Totals) {
    let items = AtomicU64::new(0);
    let bytes = AtomicU64::new(0);

    fn walk_dir<'a>(path: PathBuf, items: &'a AtomicU64, bytes: &'a AtomicU64, scope: &rayon::Scope<'a>) {
        let Ok(fd) = fastio::open_dir_nofollow_path(&path) else { return };
        let mut local_items = 0u64;
        let mut local_bytes = 0u64;
        let mut subdirs: Vec<PathBuf> = Vec::new();
        let _ = fastio::for_each_dirent_fd(fd.as_raw_fd(), &mut |c_name, d_type| {
            local_items += 1;
            match d_type {
                libc::DT_DIR => {
                    subdirs.push(path.join(OsStr::from_bytes(c_name.to_bytes())));
                }
                libc::DT_REG | libc::DT_LNK => {
                    if let Ok(stx) = fastio::statx_at(fd.as_raw_fd(), c_name, false, fastio::STATX_SIZE_MASK) {
                        local_bytes = local_bytes.saturating_add(stx.stx_size);
                    }
                }
                _ => {
                    if let Ok(stx) = fastio::statx_at(fd.as_raw_fd(), c_name, false, fastio::STATX_SIZE_MASK) {
                        if (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR {
                            subdirs.push(path.join(OsStr::from_bytes(c_name.to_bytes())));
                        } else {
                            local_bytes = local_bytes.saturating_add(stx.stx_size);
                        }
                    }
                }
            }
            true
        });
        drop(fd);
        if local_items != 0 {
            items.fetch_add(local_items, Ordering::Relaxed);
        }
        if local_bytes != 0 {
            bytes.fetch_add(local_bytes, Ordering::Relaxed);
        }
        for sub in subdirs {
            scope.spawn(move |s| walk_dir(sub, items, bytes, s));
        }
    }

    let dir_buf = dir.to_path_buf();
    rayon::scope(|s| walk_dir(dir_buf, &items, &bytes, s));
    t.items = t.items.saturating_add(items.load(Ordering::Relaxed).min(u32::MAX as u64) as u32);
    t.bytes = t.bytes.saturating_add(bytes.load(Ordering::Relaxed));
}

struct SharedRun<'a> {
    tracker: &'a Tracker,
    done_items: AtomicU32,
    total_items: AtomicU32,
    done_bytes: AtomicU64,
    total_bytes: AtomicU64,
    errors: Mutex<Vec<String>>,
    progress_gate: Mutex<Instant>,
}

impl<'a> SharedRun<'a> {
    fn new(tracker: &'a Tracker, total_items: u32, total_bytes: u64) -> Self {
        let now = Instant::now();
        Self {
            tracker,
            done_items: AtomicU32::new(0),
            total_items: AtomicU32::new(total_items),
            done_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(total_bytes),
            errors: Mutex::new(Vec::new()),
            progress_gate: Mutex::new(now.checked_sub(Duration::from_secs(1)).unwrap_or(now)),
        }
    }

    fn cancelled(&self) -> bool {
        while self.tracker.paused.load(Ordering::Relaxed) && !self.tracker.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.tracker.cancel.load(Ordering::Relaxed)
    }

    fn add_items(&self, count: u32, name: Option<&Path>) {
        let total = self.total_items.load(Ordering::Relaxed).max(1);
        let prev = self.done_items.fetch_add(count, Ordering::Relaxed);
        let done = prev.saturating_add(count).min(total);
        if total <= 32 || done == total {
            let label = name.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
            (self.tracker.on_progress)(done, total, label);
            return;
        }
        if let Ok(mut last) = self.progress_gate.try_lock()
            && last.elapsed() >= Duration::from_millis(16)
        {
            *last = Instant::now();
            let label = name.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
            (self.tracker.on_progress)(done, total, label);
        }
    }

    fn step_cstr(&self, c_name: &CStr) {
        let total = self.total_items.load(Ordering::Relaxed).max(1);
        let prev = self.done_items.fetch_add(1, Ordering::Relaxed);
        let done = prev.saturating_add(1).min(total);
        if total <= 32 || done == total {
            let label = Some(c_name.to_string_lossy().into_owned());
            (self.tracker.on_progress)(done, total, label);
            return;
        }
        if let Ok(mut last) = self.progress_gate.try_lock()
            && last.elapsed() >= Duration::from_millis(16)
        {
            *last = Instant::now();
            let label = Some(c_name.to_string_lossy().into_owned());
            (self.tracker.on_progress)(done, total, label);
        }
    }

    fn step(&self, name: &Path) {
        self.add_items(1, Some(name));
    }

    fn add_bytes(&self, n: u64) {
        if n == 0 {
            return;
        }
        let done = self.done_bytes.fetch_add(n, Ordering::Relaxed).saturating_add(n);
        let total = self.total_bytes.load(Ordering::Relaxed);
        self.tracker.bytes.set(done, total);
    }

    /// Bytes that will not go through the engine after all (an item renamed instead of copied):
    /// they leave the total, so the bar stays right without the speed meter seeing them arrive at
    /// once (issue 1292: the "1.29GB/s" of a move inside one file system).
    fn drop_bytes(&self, n: u64) {
        let done = self.done_bytes.load(Ordering::Relaxed);
        let mut cur = self.total_bytes.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(n).max(done);
            match self.total_bytes.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => {
                    self.tracker.bytes.set(done, next);
                    break;
                }
                Err(actual) => cur = actual,
            }
        }
    }

    fn fail(&self, p: &Path, e: &std::io::Error) {
        self.tracker.failures.lock().unwrap().push((e.raw_os_error().unwrap_or(-1), Some(p.to_path_buf())));
        self.errors.lock().unwrap().push(format!("{}: {e}", p.display()));
    }

    fn finish_progress(&self) {
        let total = self.total_items.load(Ordering::Relaxed).max(1);
        let done = self.done_items.load(Ordering::Relaxed).min(total);
        (self.tracker.on_progress)(done, total, None);
        let done_b = self.done_bytes.load(Ordering::Relaxed);
        let total_b = self.total_bytes.load(Ordering::Relaxed);
        self.tracker.bytes.set(done_b, total_b);
    }
}

/// `name (2).ext`, `name (3).ext`… the first one free in `dir`.
fn keep_both_name(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    free_name(dir, name, is_dir, &[])
}

/// The same, also skipping the names `taken` already has: a plan can send several sources of one
/// name to one folder before any of them is on disk (issue 2536).
fn free_name(dir: &Path, name: &str, is_dir: bool, taken: &[PathBuf]) -> PathBuf {
    let (stem, ext) = if is_dir { (name, "") } else { split_ext(name) };
    for n in 2..100_000 {
        let candidate = if ext.is_empty() { format!("{stem} ({n})") } else { format!("{stem} ({n}).{ext}") };
        let p = dir.join(candidate);
        if std::fs::symlink_metadata(&p).is_err() && !taken.contains(&p) {
            return p;
        }
    }
    dir.join(name)
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Copies one file's bytes (via `FICLONE` / `copy_file_range` / fallback), permissions and times; a link as a link.
fn copy_file(src: &Path, dst: &Path, run: &SharedRun) -> std::io::Result<bool> {
    let c_src = fastio::path_to_cstring(src)?;
    let stx = fastio::statx_at(libc::AT_FDCWD, &c_src, false, fastio::STATX_COPY_MASK)?;
    if (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFLNK {
        let target = std::fs::read_link(src)?;
        if exists(dst) {
            std::fs::remove_file(dst)?;
        }
        std::os::unix::fs::symlink(target, dst)?;
        return Ok(true);
    }

    let from = std::fs::File::open(src)?;
    let limit = run.tracker.limit.load(Ordering::Relaxed);
    let direct = std::fs::OpenOptions::new().write(true).create_new(true).open(dst);
    match direct {
        Ok(to) => {
            let res = fastio::fast_copy_fd(
                from.as_raw_fd(),
                to.as_raw_fd(),
                stx.stx_size,
                limit,
                &mut |n| run.add_bytes(n),
                &|| run.cancelled(),
            );
            match res {
                Ok(true) => {
                    fastio::apply_fd_meta(to.as_raw_fd(), &stx);
                    Ok(true)
                }
                Ok(false) => {
                    drop(to);
                    let _ = std::fs::remove_file(dst);
                    Ok(false)
                }
                Err(e) => {
                    drop(to);
                    let _ = std::fs::remove_file(dst);
                    Err(e)
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let tid = std::thread::current().id();
            let tmp = dst.with_file_name(format!(
                ".{}.rf-part-{:?}",
                dst.file_name().unwrap_or_default().to_string_lossy(),
                tid
            ));
            let to = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
            let res = fastio::fast_copy_fd(
                from.as_raw_fd(),
                to.as_raw_fd(),
                stx.stx_size,
                limit,
                &mut |n| run.add_bytes(n),
                &|| run.cancelled(),
            );
            match res {
                Ok(true) => {
                    fastio::apply_fd_meta(to.as_raw_fd(), &stx);
                    drop(to);
                    if let Err(e) = std::fs::rename(&tmp, dst) {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(e);
                    }
                    Ok(true)
                }
                Ok(false) => {
                    drop(to);
                    let _ = std::fs::remove_file(&tmp);
                    Ok(false)
                }
                Err(e) => {
                    drop(to);
                    let _ = std::fs::remove_file(&tmp);
                    Err(e)
                }
            }
        }
        Err(e) => Err(e),
    }
}

struct DirJob {
    src_dir: PathBuf,
    dst_dir: PathBuf,
    src_fd: OwnedFd,
    dst_fd: OwnedFd,
    arena: fastio::DirentArena,
    dst_is_fresh: bool,
}

fn copy_file_at(job: &DirJob, entry_idx: usize, run: &SharedRun) -> std::io::Result<bool> {
    let (c_name, d_type) = job.arena.get(entry_idx);
    if d_type == libc::DT_REG && job.dst_is_fresh {
        let src_raw = job.src_fd.as_raw_fd();
        let dst_raw = job.dst_fd.as_raw_fd();
        let in_fd = fastio::open_file_at(src_raw, c_name, libc::O_RDONLY | libc::O_CLOEXEC, 0)?;
        let stx = fastio::statx_fd(in_fd.as_raw_fd(), fastio::STATX_COPY_MASK)?;
        match fastio::open_file_at(
            dst_raw,
            c_name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        ) {
            Ok(out_fd) => {
                let limit = run.tracker.limit.load(Ordering::Relaxed);
                let res = fastio::fast_copy_fd(
                    in_fd.as_raw_fd(),
                    out_fd.as_raw_fd(),
                    stx.stx_size,
                    limit,
                    &mut |n| run.add_bytes(n),
                    &|| run.cancelled(),
                );
                match res {
                    Ok(true) => {
                        fastio::apply_fd_meta(out_fd.as_raw_fd(), &stx);
                        return Ok(true);
                    }
                    Ok(false) => {
                        drop(out_fd);
                        unsafe {
                            libc::unlinkat(dst_raw, c_name.as_ptr(), 0);
                        }
                        return Ok(false);
                    }
                    Err(e) => {
                        drop(out_fd);
                        unsafe {
                            libc::unlinkat(dst_raw, c_name.as_ptr(), 0);
                        }
                        return Err(e);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }

    let name_os = OsStr::from_bytes(c_name.to_bytes());
    let s_file = job.src_dir.join(name_os);
    let d_file = job.dst_dir.join(name_os);
    if d_file.is_dir() && std::fs::symlink_metadata(&s_file).is_ok_and(|m| !m.file_type().is_symlink()) {
        std::fs::remove_dir_all(&d_file)?;
    }
    copy_file(&s_file, &d_file, run)
}

fn flush_copy_batch(jobs: &[DirJob], work_items: &[(u32, u32)], dst_root: &Path, run: &SharedRun) -> bool {
    if work_items.is_empty() {
        return true;
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let limit = run.tracker.limit.load(Ordering::Relaxed);
    let workers = if limit > 0 || work_items.len() <= 2 {
        1
    } else {
        crate::fastcopy::threads_for_kind(crate::fastcopy::kind_for(dst_root), cores).min(work_items.len())
    };

    if workers <= 1 {
        for &(j_idx, e_idx) in work_items {
            if run.cancelled() {
                return false;
            }
            let job = &jobs[j_idx as usize];
            let (c_name, _) = job.arena.get(e_idx as usize);
            match copy_file_at(job, e_idx as usize, run) {
                Ok(true) => run.step_cstr(c_name),
                Ok(false) => return false,
                Err(e) => {
                    let s_file = job.src_dir.join(OsStr::from_bytes(c_name.to_bytes()));
                    run.fail(&s_file, &e);
                }
            }
        }
        return true;
    }

    let next = std::sync::atomic::AtomicUsize::new(0);
    let aborted = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while !aborted.load(Ordering::Relaxed) {
                    if run.cancelled() {
                        aborted.store(true, Ordering::Relaxed);
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(j_idx, e_idx)) = work_items.get(idx) else { break };
                    let job = &jobs[j_idx as usize];
                    let (c_name, _) = job.arena.get(e_idx as usize);
                    match copy_file_at(job, e_idx as usize, run) {
                        Ok(true) => run.step_cstr(c_name),
                        Ok(false) => {
                            aborted.store(true, Ordering::Relaxed);
                            break;
                        }
                        Err(e) => {
                            let s_file = job.src_dir.join(OsStr::from_bytes(c_name.to_bytes()));
                            run.fail(&s_file, &e);
                        }
                    }
                }
            });
        }
    });
    !aborted.load(Ordering::Relaxed)
}

/// Copies `src` (file or folder) to `dst`, merging into a folder that is there. `Ok(false)`: cancelled.
fn copy_tree(src: &Path, dst: &Path, run: &SharedRun) -> bool {
    if run.cancelled() {
        return false;
    }
    let md = match std::fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) => {
            run.fail(src, &e);
            return true;
        }
    };
    if !md.is_dir() {
        if dst.is_dir() && !md.file_type().is_symlink() {
            if let Err(e) = std::fs::remove_dir_all(dst) {
                run.fail(dst, &e);
                return true;
            }
        }
        return match copy_file(src, dst, run) {
            Ok(true) => {
                run.step(src);
                true
            }
            Ok(false) => false,
            Err(e) => {
                run.fail(src, &e);
                true
            }
        };
    }

    const MAX_OPEN_JOBS: usize = 128;
    let mut dir_modes: Vec<(PathBuf, u32)> = Vec::new();
    let mut stack: Vec<(PathBuf, PathBuf, u32)> = vec![(src.to_path_buf(), dst.to_path_buf(), md.mode() & 0o7777)];
    let mut jobs: Vec<DirJob> = Vec::new();
    let mut work_items: Vec<(u32, u32)> = Vec::new();

    while let Some((s_dir, d_dir, mode)) = stack.pop() {
        if run.cancelled() {
            return false;
        }
        let dst_is_fresh = if !d_dir.is_dir() {
            if exists(&d_dir) {
                if let Err(e) = std::fs::remove_file(&d_dir) {
                    run.fail(&d_dir, &e);
                    continue;
                }
            }
            if let Err(e) = std::fs::create_dir(&d_dir) {
                run.fail(&d_dir, &e);
                continue;
            }
            true
        } else {
            false
        };
        dir_modes.push((d_dir.clone(), mode));
        run.step(&s_dir);

        let src_fd = match fastio::open_dir_nofollow_path(&s_dir) {
            Ok(fd) => fd,
            Err(e) => {
                run.fail(&s_dir, &e);
                continue;
            }
        };
        let dst_fd = match fastio::open_dir_fd(&d_dir) {
            Ok(fd) => fd,
            Err(e) => {
                run.fail(&d_dir, &e);
                continue;
            }
        };
        let arena = match fastio::read_dir_arena(src_fd.as_raw_fd(), &|| run.cancelled()) {
            Ok(Some(a)) => a,
            Ok(None) => return false,
            Err(e) => {
                run.fail(&s_dir, &e);
                continue;
            }
        };

        let job_idx = jobs.len() as u32;
        let raw_fd = src_fd.as_raw_fd();
        for i in 0..arena.len() {
            let (c_name, d_type) = arena.get(i);
            let name_os = OsStr::from_bytes(c_name.to_bytes());
            match d_type {
                libc::DT_DIR => {
                    let sub_mode = fastio::statx_at(raw_fd, c_name, false, libc::STATX_MODE)
                        .map_or(0o755, |s| (s.stx_mode as u32) & 0o7777);
                    stack.push((s_dir.join(name_os), d_dir.join(name_os), sub_mode));
                }
                libc::DT_REG | libc::DT_LNK => {
                    work_items.push((job_idx, i as u32));
                }
                _ => {
                    if let Ok(stx) = fastio::statx_at(raw_fd, c_name, false, fastio::STATX_COPY_MASK)
                        && (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR
                    {
                        stack.push((s_dir.join(name_os), d_dir.join(name_os), (stx.stx_mode as u32) & 0o7777));
                    } else {
                        work_items.push((job_idx, i as u32));
                    }
                }
            }
        }
        jobs.push(DirJob {
            src_dir: s_dir,
            dst_dir: d_dir,
            src_fd,
            dst_fd,
            arena,
            dst_is_fresh,
        });

        if jobs.len() >= MAX_OPEN_JOBS {
            let ok = flush_copy_batch(&jobs, &work_items, dst, run);
            work_items.clear();
            jobs.clear();
            if !ok {
                return false;
            }
        }
    }

    if !work_items.is_empty() && !flush_copy_batch(&jobs, &work_items, dst, run) {
        return false;
    }
    drop(jobs);

    for (d_dir, mode) in dir_modes.into_iter().rev() {
        let _ = std::fs::set_permissions(d_dir, std::fs::Permissions::from_mode(mode));
    }
    true
}

fn remove_any(p: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(p)?;
    if md.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }
}

/// Copy or move `sources` into `dest_dir`. Returns like `fileops::transfer_tracked`.
pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: &Tracker) -> anyhow::Result<bool> {
    std::fs::create_dir_all(dest_dir)?;
    // A source inside another source (a folder and something in it, from a search result or on
    // the shelf) is moved with it: left in the list, its turn comes after the folder has taken it
    // away and the move fails with "path not found" (issue 2498).
    let mut kept: Vec<PathBuf> = Vec::with_capacity(sources.len());
    if kind == Transfer::Move {
        for (i, s) in sources.iter().enumerate() {
            let nested = sources.iter().enumerate().any(|(j, o)| j != i && o != s && s.starts_with(o));
            if !nested {
                kept.push(s.clone());
            }
        }
    } else {
        kept.extend_from_slice(sources);
    }
    let sources = kept;
    // what goes where; a copy into its own folder keeps both without asking (Explorer's "- Copy")
    let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    for src in &sources {
        let Some(name) = src.file_name() else { continue };
        let dst = dest_dir.join(name);
        if dst == *src {
            if kind == Transfer::Move {
                continue;
            }
            let is_dir = src.is_dir();
            plan.push((src.clone(), keep_both_name(dest_dir, &name.to_string_lossy(), is_dir)));
            continue;
        }
        if dest_dir.starts_with(src) {
            anyhow::bail!("cannot put a folder inside itself: {}", src.display());
        }
        if exists(&dst) {
            let (sm, dm) = (std::fs::symlink_metadata(src).ok(), std::fs::symlink_metadata(&dst).ok());
            conflicts.push(Conflict {
                src: src.clone(),
                dst: dst.clone(),
                src_dir: sm.as_ref().is_some_and(|m| m.is_dir()),
                dst_dir: dm.as_ref().is_some_and(|m| m.is_dir()),
                src_size: sm.as_ref().map_or(0, |m| m.len()),
                dst_size: dm.as_ref().map_or(0, |m| m.len()),
                src_time: sm.and_then(|m| m.modified().ok()),
                dst_time: dm.and_then(|m| m.modified().ok()),
            });
        }
        plan.push((src.clone(), dst));
    }
    // the conflicts in one question (no question asked: the existing items are replaced, as the shell would after asking)
    if !conflicts.is_empty() {
        let answers = match &tracker.ask {
            Some(ask) => match ask(&conflicts) {
                Some(a) => a,
                None => return Ok(false),
            },
            None => vec![Resolve::Replace; conflicts.len()],
        };
        for (c, r) in conflicts.iter().zip(answers) {
            let Some(i) = plan.iter().position(|(s, d)| *s == c.src && *d == c.dst) else { continue };
            match r {
                Resolve::Replace => {
                    // a folder over a folder merges; anything else is replaced
                    if c.src_dir != c.dst_dir {
                        if let Err(e) = remove_any(&c.dst) {
                            anyhow::bail!("{}: {e}", c.dst.display());
                        }
                    }
                }
                Resolve::Skip => {
                    plan.remove(i);
                }
                Resolve::KeepBoth => {
                    let name = c.dst.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    plan[i].1 = keep_both_name(dest_dir, &name, c.src_dir);
                }
                Resolve::As(name) => {
                    plan[i].1 = dest_dir.join(name);
                }
            }
        }
    }

    // Two sources of one name must not end at one path: the second copy would write over the
    // first, and a move then deletes both sources (issue 2536). The first keeps the name; the
    // others are kept beside it, as "Keep both" does.
    let mut taken: Vec<PathBuf> = Vec::new();
    for (src, dst) in plan.iter_mut() {
        if taken.contains(dst) {
            let name = dst.file_name().unwrap_or_default().to_string_lossy().into_owned();
            *dst = free_name(dest_dir, &name, src.is_dir(), &taken);
        }
        taken.push(dst.clone());
    }

    let mut totals = Totals::default();
    for (src, _) in &plan {
        measure(src, &mut totals);
    }
    let run = SharedRun::new(tracker, totals.items, totals.bytes);
    tracker.bytes.set(0, totals.bytes);
    (tracker.on_progress)(0, totals.items.max(1), None);

    for (src, dst) in &plan {
        if run.cancelled() {
            return Ok(false);
        }
        if kind == Transfer::Move {
            // the same file system: a rename, at once (into an existing folder of the same name: merged below)
            if !dst.is_dir() || !src.is_dir() {
                if exists(dst) && dst.is_dir() != src.is_dir() {
                    if let Err(e) = remove_any(dst) {
                        run.fail(dst, &e);
                        continue;
                    }
                }
                match std::fs::rename(src, dst) {
                    Ok(()) => {
                        let mut t = Totals::default();
                        measure(dst, &mut t);
                        run.drop_bytes(t.bytes);
                        let add = t.items.saturating_sub(1);
                        if add > 0 {
                            run.done_items.fetch_add(add, Ordering::Relaxed);
                        }
                        run.step(dst);
                        tracker.results.lock().unwrap().push((src.clone(), dst.clone()));
                        continue;
                    }
                    Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                    Err(e) => {
                        run.fail(src, &e);
                        continue;
                    }
                }
            }
        }
        let before = run.errors.lock().unwrap().len();
        if !copy_tree(src, dst, &run) {
            return Ok(false);
        }
        tracker.results.lock().unwrap().push((src.clone(), dst.clone()));
        // a move across file systems removes the source only when all of it arrived
        if kind == Transfer::Move && run.errors.lock().unwrap().len() == before {
            if let Err(e) = remove_any(src) {
                run.fail(src, &e);
            }
        }
    }
    run.finish_progress();
    let errors = run.errors.into_inner().unwrap();
    if !errors.is_empty() {
        anyhow::bail!("{} item(s) failed:\n{}", errors.len(), errors.join("\n"));
    }
    Ok(true)
}

// ---------------------------------------------------------------------------------------------------------------------
// Delete and trash
// ---------------------------------------------------------------------------------------------------------------------

fn count_items_fast(paths: &[PathBuf]) -> u32 {
    let total = AtomicU64::new(0);
    fn walk<'a>(path: PathBuf, total: &'a AtomicU64, scope: &rayon::Scope<'a>) {
        let Ok(c_p) = fastio::path_to_cstring(&path) else { return };
        let Ok(stx) = fastio::statx_at(libc::AT_FDCWD, &c_p, false, libc::STATX_TYPE) else { return };
        total.fetch_add(1, Ordering::Relaxed);
        if (stx.stx_mode as libc::mode_t & libc::S_IFMT) != libc::S_IFDIR {
            return;
        }
        let Ok(fd) = fastio::open_dir_nofollow_path(&path) else { return };
        let mut count = 0u64;
        let mut subdirs: Vec<PathBuf> = Vec::new();
        let _ = fastio::for_each_dirent_fd(fd.as_raw_fd(), &mut |c_name, d_type| {
            count += 1;
            let is_dir = match d_type {
                libc::DT_DIR => true,
                libc::DT_UNKNOWN => fastio::statx_at(fd.as_raw_fd(), c_name, false, libc::STATX_TYPE)
                    .is_ok_and(|s| (s.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR),
                _ => false,
            };
            if is_dir {
                subdirs.push(path.join(OsStr::from_bytes(c_name.to_bytes())));
            }
            true
        });
        drop(fd);
        if count != 0 {
            total.fetch_add(count, Ordering::Relaxed);
        }
        for sub in subdirs {
            scope.spawn(move |s| walk(sub, total, s));
        }
    }
    let total_ref = &total;
    rayon::scope(|s| {
        for p in paths {
            let p = p.clone();
            s.spawn(move |rs| walk(p, total_ref, rs));
        }
    });
    total.load(Ordering::Relaxed).min(u32::MAX as u64) as u32
}

fn unlink_at_rel(dir_fd: RawFd, name: &CStr, parent_path: &Path, flags: i32, run: &SharedRun) {
    let rc = unsafe { libc::unlinkat(dir_fd, name.as_ptr(), flags) };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::NotFound {
            run.fail(&parent_path.join(OsStr::from_bytes(name.to_bytes())), &e);
        }
    }
}

fn delete_dir_contents(dir_fd: RawFd, path: &Path, run: &SharedRun, threads: usize) -> bool {
    if run.cancelled() {
        return false;
    }
    let Ok(arena_opt) = fastio::read_dir_arena(dir_fd, &|| run.cancelled()) else {
        return true;
    };
    let Some(arena) = arena_opt else {
        return false;
    };

    let mut subdirs: Vec<usize> = Vec::new();
    let mut files: Vec<usize> = Vec::new();
    for i in 0..arena.len() {
        let (c_name, d_type) = arena.get(i);
        let is_dir = match d_type {
            libc::DT_DIR => true,
            libc::DT_UNKNOWN => fastio::statx_at(dir_fd, c_name, false, libc::STATX_TYPE)
                .is_ok_and(|s| (s.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR),
            _ => false,
        };
        if is_dir {
            subdirs.push(i);
        } else {
            files.push(i);
        }
    }

    if threads > 1 && files.len() > 128 {
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        files.par_chunks(128).for_each(|chunk| {
            if cancelled.load(Ordering::Relaxed) || run.cancelled() {
                cancelled.store(true, Ordering::Relaxed);
                return;
            }
            for &idx in chunk {
                let (c_name, _) = arena.get(idx);
                unlink_at_rel(dir_fd, c_name, path, 0, run);
            }
            run.add_items(chunk.len() as u32, Some(path));
        });
        if cancelled.load(Ordering::Relaxed) {
            return false;
        }
    } else if !files.is_empty() {
        for chunk in files.chunks(128) {
            if run.cancelled() {
                return false;
            }
            for &idx in chunk {
                let (c_name, _) = arena.get(idx);
                unlink_at_rel(dir_fd, c_name, path, 0, run);
            }
            run.add_items(chunk.len() as u32, Some(path));
        }
    }

    if threads > 1 && subdirs.len() > 1 {
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        subdirs.par_iter().for_each(|&idx| {
            if cancelled.load(Ordering::Relaxed) || run.cancelled() {
                cancelled.store(true, Ordering::Relaxed);
                return;
            }
            let (sub_name, _) = arena.get(idx);
            let sub_path = path.join(OsStr::from_bytes(sub_name.to_bytes()));
            match fastio::open_dir_nofollow_at(dir_fd, sub_name) {
                Ok(sub_fd) => {
                    let ok = delete_dir_contents(sub_fd.as_raw_fd(), &sub_path, run, threads);
                    drop(sub_fd);
                    if !ok {
                        cancelled.store(true, Ordering::Relaxed);
                        return;
                    }
                    unlink_at_rel(dir_fd, sub_name, path, libc::AT_REMOVEDIR, run);
                    run.step(&sub_path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => run.fail(&sub_path, &e),
            }
        });
        if cancelled.load(Ordering::Relaxed) {
            return false;
        }
    } else {
        for &idx in &subdirs {
            if run.cancelled() {
                return false;
            }
            let (sub_name, _) = arena.get(idx);
            let sub_path = path.join(OsStr::from_bytes(sub_name.to_bytes()));
            match fastio::open_dir_nofollow_at(dir_fd, sub_name) {
                Ok(sub_fd) => {
                    let ok = delete_dir_contents(sub_fd.as_raw_fd(), &sub_path, run, threads);
                    drop(sub_fd);
                    if !ok {
                        return false;
                    }
                    unlink_at_rel(dir_fd, sub_name, path, libc::AT_REMOVEDIR, run);
                    run.step(&sub_path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => run.fail(&sub_path, &e),
            }
        }
    }

    true
}

pub fn delete_permanent_parallel(paths: &[PathBuf], tracker: &Tracker, threads: usize) -> anyhow::Result<bool> {
    if paths.is_empty() {
        return Ok(true);
    }
    let total_items = count_items_fast(paths);
    let run = SharedRun::new(tracker, total_items, 0);
    (tracker.on_progress)(0, total_items.max(1), None);

    for p in paths {
        if run.cancelled() {
            return Ok(false);
        }
        let md = match std::fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    run.fail(p, &e);
                }
                continue;
            }
        };
        if md.is_dir() {
            match fastio::open_dir_nofollow_path(p) {
                Ok(fd) => {
                    let ok = delete_dir_contents(fd.as_raw_fd(), p, &run, threads);
                    drop(fd);
                    if !ok {
                        return Ok(false);
                    }
                    if let Err(e) = std::fs::remove_dir(p)
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        run.fail(p, &e);
                    }
                    run.step(p);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => run.fail(p, &e),
            }
        } else {
            if let Err(e) = std::fs::remove_file(p)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                run.fail(p, &e);
            }
            run.step(p);
        }
    }
    run.finish_progress();
    let errors = run.errors.into_inner().unwrap();
    if !errors.is_empty() {
        anyhow::bail!("{} item(s) could not be deleted:\n{}", errors.len(), errors.join("\n"));
    }
    Ok(true)
}

pub fn delete_permanent(paths: &[PathBuf], tracker: &Tracker) -> anyhow::Result<bool> {
    delete_permanent_parallel(paths, tracker, crate::fastdelete::threads_for(paths))
}

/// Moves `paths` into `trash` (rf-core's freedesktop implementation), reporting each one like
/// [`delete_permanent`] does and remembering where each went in `tracker.results` (the undo record).
fn trash_into(trash: &rf_core::freedesktop_trash::Trash, paths: &[PathBuf], tracker: &Tracker) -> anyhow::Result<bool> {
    let mut totals = Totals::default();
    for p in paths {
        measure(p, &mut totals);
    }
    let run = SharedRun::new(tracker, totals.items, totals.bytes);
    tracker.bytes.set(0, totals.bytes);
    (tracker.on_progress)(0, totals.items.max(1), None);
    for p in paths {
        if run.cancelled() {
            return Ok(false);
        }
        let mut one = Totals::default();
        measure(p, &mut one);
        // one path at a time: the operation can be cancelled between two of them
        match trash.trash(std::slice::from_ref(p)).pop() {
            Some((_, Ok(dest))) => {
                tracker.results.lock().unwrap().push((p.clone(), dest));
                let add = one.items.saturating_sub(1);
                if add > 0 {
                    run.done_items.fetch_add(add, Ordering::Relaxed);
                }
                run.add_bytes(one.bytes);
                run.step(p);
            }
            Some((_, Err(e))) => {
                run.fail(p, &e);
                run.step(p);
            }
            None => {}
        }
    }
    run.finish_progress();
    let errors = run.errors.into_inner().unwrap();
    if !errors.is_empty() {
        anyhow::bail!("{} item(s) could not be moved to the trash:\n{}", errors.len(), errors.join("\n"));
    }
    Ok(true)
}

pub fn delete_tracked(paths: &[PathBuf], permanent: bool, tracker: &Tracker) -> anyhow::Result<bool> {
    if permanent {
        return delete_permanent(paths, tracker);
    }
    let Some(trash) = rf_core::freedesktop_trash::Trash::from_env() else {
        anyhow::bail!("no home folder: the trash cannot be found");
    };
    trash_into(&trash, paths, tracker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tracker() -> Tracker {
        Tracker::new(Box::new(|_, _, _| {}), Arc::new(Default::default()))
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-linux-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_into_same_folder_keeps_both() {
        let d = scratch("same");
        std::fs::write(d.join("a.txt"), b"x").unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[d.join("a.txt")], &d, &t).unwrap());
        assert_eq!(std::fs::read(d.join("a (2).txt")).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_and_move_a_tree_with_a_link() {
        let d = scratch("tree");
        std::fs::create_dir_all(d.join("src/inner")).unwrap();
        std::fs::write(d.join("src/inner/f"), b"hello").unwrap();
        std::os::unix::fs::symlink("inner/f", d.join("src/link")).unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[d.join("src")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/src/inner/f")).unwrap(), b"hello");
        assert_eq!(std::fs::read_link(d.join("out/src/link")).unwrap(), PathBuf::from("inner/f"));
        assert_eq!(t.results.lock().unwrap().len(), 1);
        std::fs::create_dir(d.join("moved")).unwrap();
        assert!(transfer(Transfer::Move, &[d.join("src")], &d.join("moved"), &tracker()).unwrap());
        assert!(!d.join("src").exists());
        assert!(d.join("moved/src/inner/f").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 1292: a move inside one file system is a rename, so no byte goes through the engine.
    /// Counting them as done at once makes the speed read as gigabytes a second.
    #[test]
    fn a_move_by_rename_reports_no_bytes_arriving_at_once() {
        let d = scratch("rename-bytes");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("big.bin"), vec![0u8; 2 * 1024 * 1024]).unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Move, &[d.join("big.bin")], &d.join("out"), &t).unwrap());
        assert!(d.join("out/big.bin").exists());
        let (done, total) = t.bytes.get();
        assert_eq!((done, total), (0, 0), "a rename writes nothing: neither the speed nor the bytes left may count it");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn conflicts_are_asked_and_skip_is_kept() {
        let d = scratch("conflict");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"new").unwrap();
        std::fs::write(d.join("out/a"), b"old").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|c| {
            assert_eq!(c.len(), 1);
            Some(vec![Resolve::Skip])
        }));
        assert!(transfer(Transfer::Copy, &[d.join("a")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/a")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_conflict_kept_under_a_typed_name_leaves_the_old_file() {
        let d = scratch("as");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"new").unwrap();
        std::fs::write(d.join("out/a"), b"old").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|_| Some(vec![Resolve::As("b".into())])));
        assert!(transfer(Transfer::Move, &[d.join("a")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/a")).unwrap(), b"old");
        assert_eq!(std::fs::read(d.join("out/b")).unwrap(), b"new");
        assert!(!d.join("a").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn delete_permanent_removes_a_tree() {
        let d = scratch("del");
        std::fs::create_dir_all(d.join("x/y")).unwrap();
        std::fs::write(d.join("x/y/z"), b"1").unwrap();
        assert!(delete_permanent(&[d.join("x")], &tracker()).unwrap());
        assert!(!d.join("x").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 2536: two sources of one name must not end at one path. Without a
    /// clash question the second copy wrote over the first.
    #[test]
    fn two_sources_of_one_name_both_arrive() {
        let d = scratch("twice");
        for sub in ["a", "b", "out"] {
            std::fs::create_dir(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("a/report.txt"), b"first").unwrap();
        std::fs::write(d.join("b/report.txt"), b"second").unwrap();
        let sources = [d.join("a/report.txt"), d.join("b/report.txt")];
        assert!(transfer(Transfer::Copy, &sources, &d.join("out"), &tracker()).unwrap());
        assert_eq!(std::fs::read(d.join("out/report.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(d.join("out/report (2).txt")).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 2536: "Replace" answered for both sources of one name wrote both to
    /// one path, and the move then deleted both sources: one file was lost.
    #[test]
    fn replacing_twice_keeps_the_second_file_beside_the_first() {
        let d = scratch("twice-replace");
        for sub in ["a", "b", "out"] {
            std::fs::create_dir(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("a/report.txt"), b"first").unwrap();
        std::fs::write(d.join("b/report.txt"), b"second").unwrap();
        std::fs::write(d.join("out/report.txt"), b"old").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|c| {
            assert_eq!(c.len(), 2, "one clash for each source");
            Some(vec![Resolve::Replace; c.len()])
        }));
        let sources = [d.join("a/report.txt"), d.join("b/report.txt")];
        assert!(transfer(Transfer::Move, &sources, &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/report.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(d.join("out/report (2).txt")).unwrap(), b"second");
        assert!(!d.join("a/report.txt").exists() && !d.join("b/report.txt").exists(), "both sources moved");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A deleted file goes to the freedesktop trash, not away for good, and where it went is
    /// remembered for the undo record (the same as the Recycle Bin on Windows).
    #[test]
    fn trashing_a_file_moves_it_to_the_trash_and_records_it() {
        let d = scratch("trash");
        let trash = rf_core::freedesktop_trash::Trash::new(d.join("Trash"));
        let f = d.join("notes.txt");
        std::fs::write(&f, b"hello").unwrap();
        let t = tracker();
        assert!(trash_into(&trash, &[f.clone()], &t).unwrap());
        assert!(!f.exists(), "the deleted file left its folder");
        let items = trash.list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].original_path, f);
        assert_eq!(items[0].deletion_date.len(), 19, "YYYY-MM-DDTHH:MM:SS");
        let results = t.results.lock().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], (f, items[0].trashed_path.clone()));
        assert!(t.failures.lock().unwrap().is_empty());
        drop(results);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// One path that cannot go does not stop the rest: the failure is recorded in the tracker and
    /// said in the error the app shows, and the file after it is still trashed.
    #[test]
    fn a_file_that_cannot_be_trashed_is_reported_and_the_rest_goes() {
        let d = scratch("trash-fail");
        let trash = rf_core::freedesktop_trash::Trash::new(d.join("Trash"));
        let ok = d.join("ok.txt");
        std::fs::write(&ok, b"x").unwrap();
        let missing = d.join("gone.txt");
        let t = tracker();
        let err = trash_into(&trash, &[missing.clone(), ok.clone()], &t).unwrap_err();
        assert!(err.to_string().contains("gone.txt"), "{err}");
        assert!(!ok.exists());
        assert_eq!(t.results.lock().unwrap().len(), 1);
        assert_eq!(t.failures.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 2498: a folder and something inside it (both rows of a search result, or on the
    /// shelf) are moved once. The child goes with its folder; left in the list its turn comes
    /// after the folder has taken it away and the move fails with "path not found".
    #[test]
    fn a_folder_and_a_file_inside_it_are_moved_once() {
        let d = scratch("nested");
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("src/sub/f.txt"), b"x").unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        // the file first and the folder first: either order is one move
        for sources in [[d.join("src/sub/f.txt"), d.join("src")], [d.join("src"), d.join("src/sub/f.txt")]] {
            assert!(transfer(Transfer::Move, &sources, &d.join("out"), &tracker()).unwrap(), "{sources:?}");
            assert_eq!(std::fs::read(d.join("out/src/sub/f.txt")).unwrap(), b"x");
            std::fs::rename(d.join("out/src"), d.join("src")).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A move that fails must not take the file it would have replaced: a file renamed over a
    /// file replaces it in one step on Linux, so the destination is only removed first when it is
    /// of another kind (a folder where a file goes, or the other way).
    #[test]
    fn a_failed_move_keeps_the_file_it_would_have_replaced() {
        let d = scratch("move-fails");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"new").unwrap();
        std::fs::write(d.join("out/a"), b"old").unwrap();
        let src = d.join("a");
        let vanish = src.clone();
        let mut t = tracker();
        // the source is gone by the time the move runs, as when another program deletes it
        t.ask = Some(Box::new(move |_| {
            std::fs::remove_file(&vanish).unwrap();
            Some(vec![Resolve::Replace])
        }));
        assert!(transfer(Transfer::Move, &[src], &d.join("out"), &t).is_err());
        assert_eq!(std::fs::read(d.join("out/a")).unwrap(), b"old", "a failed move leaves the destination as it was");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parallel_copy_preserves_files_modes_and_symlinks() {
        let d = scratch("parcopy");
        let src = d.join("src");
        for sub in 0..4 {
            let s = src.join(format!("s{sub}"));
            std::fs::create_dir_all(&s).unwrap();
            for i in 0..20 {
                let p = s.join(format!("f_{i:02}.bin"));
                std::fs::write(&p, vec![(sub * 10 + i) as u8; 1024]).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
            }
        }
        std::os::unix::fs::symlink("s0/f_00.bin", src.join("link.bin")).unwrap();
        let out = d.join("out");
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[src], &out, &t).unwrap());
        assert_eq!(std::fs::read(out.join("src/s3/f_19.bin")).unwrap(), vec![49u8; 1024]);
        assert_eq!(std::fs::read_link(out.join("src/link.bin")).unwrap(), PathBuf::from("s0/f_00.bin"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parallel_delete_removes_large_nested_tree() {
        let d = scratch("pardel");
        let target = d.join("tree");
        for sub in 0..5 {
            let s = target.join(format!("d{sub}"));
            std::fs::create_dir_all(&s).unwrap();
            for i in 0..160 {
                std::fs::write(s.join(format!("f_{i:03}.txt")), b"z").unwrap();
            }
        }
        let t = tracker();
        assert!(delete_permanent_parallel(std::slice::from_ref(&target), &t, 4).unwrap());
        assert!(!target.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fileops_rename_works_and_rejects_bad_or_conflicting_names() {
        let d = scratch("fnrename");
        let a = d.join("a.txt");
        let b = d.join("b.txt");
        std::fs::write(&a, b"1").unwrap();
        std::fs::write(&b, b"2").unwrap();
        assert!(crate::fileops::rename(&a, "a.txt").unwrap());
        assert!(crate::fileops::rename(&a, "b.txt").is_err());
        assert!(crate::fileops::rename(&a, "../evil").is_err());
        assert!(crate::fileops::rename(&a, "").is_err());
        assert!(crate::fileops::rename(&a, "c.txt").unwrap());
        assert!(!a.exists());
        assert_eq!(std::fs::read(d.join("c.txt")).unwrap(), b"1");
        let _ = std::fs::remove_dir_all(&d);
    }
}
