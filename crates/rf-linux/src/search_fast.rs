// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

//! Parallel `getdents64` recursive search and lightweight in-memory Linux path indexer.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use crossbeam_channel::RecvTimeoutError;
use rayon::prelude::*;

use crate::fastio;
use crate::search::{SearchHit, SearchQuery, SearchStats};

const BATCH: usize = 200;

const VIRTUAL_ROOT_SKIPS: &[&str] = &["/proc", "/sys", "/dev"];
const INDEX_SKIP_PREFIXES: &[&str] = &["/proc", "/sys", "/dev", "/run", "/tmp", "/snap"];

fn is_virtual_skip(path: &Path) -> bool {
    VIRTUAL_ROOT_SKIPS.iter().any(|s| path == Path::new(s))
}

fn is_index_skip(path: &Path) -> bool {
    INDEX_SKIP_PREFIXES.iter().any(|s| path == Path::new(s))
}

/// Case and Turkish-letter folding matching `rf-win::search` (`I/İ/ı -> i`, `ş -> s`, `ğ -> g`,
/// `ü/û -> u`, `ö -> o`, `ç -> c`, `â -> a`).
pub(crate) fn fold(s: &str) -> Vec<char> {
    s.to_lowercase()
        .chars()
        .filter(|&c| c != '\u{307}')
        .map(|c| match c {
            'ı' | 'î' => 'i',
            'ş' => 's',
            'ğ' => 'g',
            'ü' | 'û' => 'u',
            'ö' => 'o',
            'ç' => 'c',
            'â' => 'a',
            c => c,
        })
        .collect()
}

pub(crate) enum Matcher {
    All,
    Substr {
        chars: Vec<char>,
        ascii: Option<Vec<u8>>,
    },
    Glob(Vec<char>),
    Ext(Box<Matcher>, rf_core::namefilter::NameFilter),
}

impl Matcher {
    pub(crate) fn new(pattern: &str) -> Self {
        if rf_core::namefilter::has_ext_word(pattern) {
            let f = rf_core::namefilter::parse(pattern);
            return Matcher::Ext(Box::new(Matcher::new(&f.name)), f);
        }
        let p = fold(pattern.trim());
        if p.is_empty() {
            Matcher::All
        } else if p.iter().any(|&c| c == '*' || c == '?') {
            Matcher::Glob(p)
        } else {
            let ascii = if p.iter().all(|c| c.is_ascii()) {
                Some(p.iter().map(|&c| c as u8).collect())
            } else {
                None
            };
            Matcher::Substr { chars: p, ascii }
        }
    }

    pub(crate) fn is_match(&self, name: &str) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Substr { chars, ascii } => {
                if let Some(needle) = ascii
                    && name.is_ascii()
                {
                    let hay = name.as_bytes();
                    return hay.len() >= needle.len()
                        && hay.windows(needle.len()).any(|w| {
                            w.iter().zip(needle.iter()).all(|(&a, &b)| a.to_ascii_lowercase() == b)
                        });
                }
                let n = fold(name);
                n.len() >= chars.len() && n.windows(chars.len()).any(|w| w == chars.as_slice())
            }
            Matcher::Glob(p) => glob_match(p, &fold(name)),
            Matcher::Ext(m, f) => f.ext_ok(name) && m.is_match(name),
        }
    }
}

fn glob_match(p: &[char], n: &[char]) -> bool {
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub(crate) fn run_search(
    query: &SearchQuery,
    cancel: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<SearchHit>),
) -> anyhow::Result<SearchStats> {
    if cancel() {
        return Ok(SearchStats { cancelled: true, ..Default::default() });
    }
    let root_fd = fastio::open_dir_fd(&query.root)?;
    let max_results = if query.max_results == 0 { usize::MAX } else { query.max_results };
    let matcher = Matcher::new(&query.pattern);
    let include_hidden = query.include_hidden;

    let stop = AtomicBool::new(false);
    let truncated_flag = AtomicBool::new(false);
    let dirs_scanned = AtomicUsize::new(0);
    let entries_scanned = AtomicUsize::new(0);
    let skipped_dirs = AtomicUsize::new(0);
    let hits_queued = AtomicUsize::new(0);

    let (tx, rx) = crossbeam_channel::unbounded::<SearchHit>();

    struct Ctx<'a> {
        matcher: &'a Matcher,
        include_hidden: bool,
        max_results: usize,
        stop: &'a AtomicBool,
        truncated: &'a AtomicBool,
        dirs_scanned: &'a AtomicUsize,
        entries_scanned: &'a AtomicUsize,
        skipped_dirs: &'a AtomicUsize,
        hits_queued: &'a AtomicUsize,
        tx: crossbeam_channel::Sender<SearchHit>,
    }

    fn visit_fd<'a>(
        dir_fd: std::os::fd::OwnedFd,
        dir_path: PathBuf,
        ctx: &'a Ctx<'a>,
        scope: &rayon::Scope<'a>,
    ) {
        if ctx.stop.load(Ordering::Relaxed) {
            return;
        }
        ctx.dirs_scanned.fetch_add(1, Ordering::Relaxed);
        let raw_fd = dir_fd.as_raw_fd();
        let mut local_entries = 0usize;
        let mut subdirs: Vec<PathBuf> = Vec::new();

        let read_res = fastio::for_each_dirent_fd(raw_fd, &mut |c_name, d_type| {
            if ctx.stop.load(Ordering::Relaxed) {
                return false;
            }
            let bytes = c_name.to_bytes();
            let hidden = bytes.starts_with(b".");
            if !ctx.include_hidden && hidden {
                return true;
            }
            local_entries += 1;

            let name_cow = String::from_utf8_lossy(bytes);
            let name = name_cow.as_ref();

            let is_dir = match d_type {
                libc::DT_DIR => true,
                libc::DT_LNK => false,
                libc::DT_UNKNOWN => fastio::statx_at(raw_fd, c_name, false, libc::STATX_TYPE)
                    .is_ok_and(|s| (s.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR),
                _ => false,
            };

            if ctx.matcher.is_match(name) {
                let prev = ctx.hits_queued.fetch_add(1, Ordering::Relaxed);
                if prev >= ctx.max_results {
                    ctx.hits_queued.fetch_sub(1, Ordering::Relaxed);
                    ctx.truncated.store(true, Ordering::Relaxed);
                    ctx.stop.store(true, Ordering::Relaxed);
                    return false;
                }
                if let Ok(entry) = fastio::statx_entry_at(raw_fd, c_name, d_type) {
                    let hit = SearchHit {
                        path: dir_path.join(OsStr::from_bytes(bytes)),
                        entry,
                    };
                    if ctx.tx.send(hit).is_err() {
                        ctx.stop.store(true, Ordering::Relaxed);
                        return false;
                    }
                } else {
                    ctx.hits_queued.fetch_sub(1, Ordering::Relaxed);
                }
            }

            if is_dir {
                let child = dir_path.join(OsStr::from_bytes(bytes));
                if !is_virtual_skip(&child) {
                    subdirs.push(child);
                }
            }
            true
        });
        drop(dir_fd);

        if local_entries > 0 {
            ctx.entries_scanned.fetch_add(local_entries, Ordering::Relaxed);
        }
        if read_res.is_err() {
            ctx.skipped_dirs.fetch_add(1, Ordering::Relaxed);
            return;
        }
        for sub in subdirs {
            if ctx.stop.load(Ordering::Relaxed) {
                break;
            }
            scope.spawn(move |s| {
                if ctx.stop.load(Ordering::Relaxed) {
                    return;
                }
                match fastio::open_dir_nofollow_path(&sub) {
                    Ok(fd) => visit_fd(fd, sub, ctx, s),
                    Err(_) => {
                        ctx.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    }

    let mut total_hits = 0usize;
    let mut was_cancelled = false;

    std::thread::scope(|s| {
        let stop_ref = &stop;
        let truncated_ref = &truncated_flag;
        let dirs_ref = &dirs_scanned;
        let entries_ref = &entries_scanned;
        let skipped_ref = &skipped_dirs;
        let hits_ref = &hits_queued;
        let matcher_ref = &matcher;
        let root_buf = query.root.clone();

        s.spawn(move || {
            let ctx = Ctx {
                matcher: matcher_ref,
                include_hidden,
                max_results,
                stop: stop_ref,
                truncated: truncated_ref,
                dirs_scanned: dirs_ref,
                entries_scanned: entries_ref,
                skipped_dirs: skipped_ref,
                hits_queued: hits_ref,
                tx,
            };
            let ctx_ref = &ctx;
            rayon::scope(|rs| {
                visit_fd(root_fd, root_buf, ctx_ref, rs);
            });
        });

        let mut batch = Vec::with_capacity(BATCH);
        loop {
            if cancel() {
                was_cancelled = true;
                stop.store(true, Ordering::Relaxed);
                break;
            }
            match rx.recv_timeout(Duration::from_millis(15)) {
                Ok(hit) => {
                    batch.push(hit);
                    total_hits += 1;
                    while batch.len() < BATCH {
                        match rx.try_recv() {
                            Ok(h) => {
                                batch.push(h);
                                total_hits += 1;
                            }
                            Err(_) => break,
                        }
                    }
                    if !batch.is_empty() {
                        on_batch(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        if !was_cancelled && !batch.is_empty() {
            on_batch(batch);
        }
    });

    Ok(SearchStats {
        dirs_scanned: dirs_scanned.load(Ordering::Relaxed),
        entries_scanned: entries_scanned.load(Ordering::Relaxed),
        hits: total_hits,
        skipped_dirs: skipped_dirs.load(Ordering::Relaxed),
        truncated: truncated_flag.load(Ordering::Relaxed),
        cancelled: was_cancelled,
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// Lightweight In-Memory Linux Indexer
// ---------------------------------------------------------------------------------------------------------------------

pub mod indexer_impl {
    use super::*;
    use crate::indexer::State;

    const ROOT_PARENT: u32 = u32::MAX;

    struct IdxEntry {
        parent: u32,
        name: String,
        is_dir: bool,
        hidden: bool,
    }

    struct RootIndex {
        root: PathBuf,
        entries: Vec<IdxEntry>,
        mem_bytes: usize,
    }

    impl RootIndex {
        fn build_path(&self, mut idx: u32) -> PathBuf {
            let mut parts: Vec<&str> = Vec::new();
            while idx != ROOT_PARENT {
                let e = &self.entries[idx as usize];
                parts.push(&e.name);
                idx = e.parent;
            }
            let mut out = PathBuf::with_capacity(self.root.as_os_str().len() + 64);
            out.push(&self.root);
            for part in parts.into_iter().rev() {
                out.push(part);
            }
            out
        }
    }

    enum RootSlot {
        Building { live: Arc<AtomicUsize> },
        Ready(Arc<RootIndex>),
        Failed,
    }

    struct Engine {
        generation: AtomicU64,
        slots: RwLock<HashMap<PathBuf, RootSlot>>,
    }

    fn engine() -> &'static Engine {
        static ENGINE: OnceLock<Engine> = OnceLock::new();
        ENGINE.get_or_init(|| Engine {
            generation: AtomicU64::new(0),
            slots: RwLock::new(HashMap::new()),
        })
    }

    pub fn local_roots(_hard_drives: bool) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        if let Some(home) = dirs::home_dir() {
            out.push(home);
        }
        for d in crate::drives::list_drives() {
            if matches!(d.kind, crate::drives::DriveKind::Fixed)
                && !d.no_media
                && d.root != Path::new("/")
                && d.root.exists()
                && !out.iter().any(|p| *p == d.root)
            {
                out.push(d.root);
            }
        }
        out
    }

    pub fn network_roots() -> Vec<PathBuf> {
        crate::drives::list_drives()
            .into_iter()
            .filter(|d| matches!(d.kind, crate::drives::DriveKind::Network) && !d.no_media && d.root.exists())
            .map(|d| d.root)
            .collect()
    }

    pub fn roots_for_letters(letters: &[String]) -> Vec<PathBuf> {
        let drives = crate::drives::list_drives();
        let mut out = Vec::new();
        for l in letters {
            let Some(ch) = l.chars().next() else { continue };
            if let Some(d) = drives.iter().find(|d| d.letter.eq_ignore_ascii_case(&ch) && !d.no_media && d.root.exists())
                && !out.contains(&d.root)
            {
                out.push(d.root.clone());
            }
        }
        out
    }

    pub fn start(roots: Vec<PathBuf>, _dir: PathBuf) {
        let eng = engine();
        let epoch = eng.generation.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let mut unique: Vec<PathBuf> = Vec::with_capacity(roots.len());
        for r in roots {
            if !unique.contains(&r) {
                unique.push(r);
            }
        }

        let mut counters: Vec<(PathBuf, Arc<AtomicUsize>)> = Vec::with_capacity(unique.len());
        {
            let mut guard = eng.slots.write().unwrap();
            guard.clear();
            for r in unique {
                let live = Arc::new(AtomicUsize::new(0));
                counters.push((r.clone(), live.clone()));
                guard.insert(r, RootSlot::Building { live });
            }
        }

        if counters.is_empty() {
            return;
        }

        let _ = std::thread::Builder::new().name("rf-linux-indexer".into()).spawn(move || {
            for (root, live) in counters {
                if engine().generation.load(Ordering::Relaxed) != epoch {
                    return;
                }
                match walk_root(&root, epoch, &live) {
                    Some(idx) => {
                        if engine().generation.load(Ordering::Relaxed) != epoch {
                            return;
                        }
                        let mut guard = engine().slots.write().unwrap();
                        guard.insert(root, RootSlot::Ready(Arc::new(idx)));
                    }
                    None => {
                        if engine().generation.load(Ordering::Relaxed) != epoch {
                            return;
                        }
                        let mut guard = engine().slots.write().unwrap();
                        guard.insert(root, RootSlot::Failed);
                    }
                }
            }
        });
    }

    fn walk_root(root: &Path, epoch: u64, live: &AtomicUsize) -> Option<RootIndex> {
        let root_fd = fastio::open_dir_fd(root).ok()?;
        let mut entries: Vec<IdxEntry> = Vec::new();
        let mut mem_bytes: usize = 0;

        // BFS/DFS queue of `(dir_fd, full_path, parent_idx, ancestor_hidden)`
        let mut queue: Vec<(std::os::fd::OwnedFd, PathBuf, u32, bool)> =
            vec![(root_fd, root.to_path_buf(), ROOT_PARENT, false)];

        while let Some((fd, dir_path, parent_idx, ancestor_hidden)) = queue.pop() {
            if engine().generation.load(Ordering::Relaxed) != epoch {
                return None;
            }
            let raw_fd = fd.as_raw_fd();
            let mut child_dirs: Vec<(PathBuf, u32, bool)> = Vec::new();

            let _ = fastio::for_each_dirent_fd(raw_fd, &mut |c_name, d_type| {
                if engine().generation.load(Ordering::Relaxed) != epoch {
                    return false;
                }
                let bytes = c_name.to_bytes();
                let name = String::from_utf8_lossy(bytes).into_owned();
                let hidden = ancestor_hidden || bytes.starts_with(b".");
                let is_dir = match d_type {
                    libc::DT_DIR => true,
                    libc::DT_LNK => false,
                    libc::DT_UNKNOWN => fastio::statx_at(raw_fd, c_name, false, libc::STATX_TYPE)
                        .is_ok_and(|s| (s.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFDIR),
                    _ => false,
                };
                let Ok(idx_u32) = u32::try_from(entries.len()) else {
                    return false;
                };
                mem_bytes += std::mem::size_of::<IdxEntry>() + name.capacity();
                entries.push(IdxEntry {
                    parent: parent_idx,
                    name,
                    is_dir,
                    hidden,
                });
                if is_dir {
                    let child = dir_path.join(OsStr::from_bytes(bytes));
                    if !is_index_skip(&child) {
                        child_dirs.push((child, idx_u32, hidden));
                    }
                }
                true
            });
            drop(fd);
            live.store(entries.len(), Ordering::Relaxed);

            for (child_path, p_idx, hid) in child_dirs {
                if let Ok(sub_fd) = fastio::open_dir_nofollow_path(&child_path) {
                    queue.push((sub_fd, child_path, p_idx, hid));
                }
            }
        }

        Some(RootIndex {
            root: root.to_path_buf(),
            entries,
            mem_bytes,
        })
    }

    pub fn stop() {
        let eng = engine();
        eng.generation.fetch_add(1, Ordering::SeqCst);
        eng.slots.write().unwrap().clear();
    }

    pub fn status() -> Vec<(PathBuf, State, usize, usize)> {
        let guard = engine().slots.read().unwrap();
        guard
            .iter()
            .map(|(root, slot)| match slot {
                RootSlot::Building { live } => (root.clone(), State::Building, live.load(Ordering::Relaxed), 0),
                RootSlot::Ready(idx) => (root.clone(), State::Ready, idx.entries.len(), idx.mem_bytes),
                RootSlot::Failed => (root.clone(), State::Failed, 0, 0),
            })
            .collect()
    }

    pub fn entries_so_far() -> Vec<(PathBuf, usize)> {
        let guard = engine().slots.read().unwrap();
        guard
            .iter()
            .map(|(root, slot)| match slot {
                RootSlot::Building { live } => (root.clone(), live.load(Ordering::Relaxed)),
                RootSlot::Ready(idx) => (root.clone(), idx.entries.len()),
                RootSlot::Failed => (root.clone(), 0),
            })
            .collect()
    }

    pub fn running() -> bool {
        let guard = engine().slots.read().unwrap();
        !guard.is_empty()
    }

    pub fn release_drive(letter: char) -> usize {
        let targets: Vec<PathBuf> = crate::drives::list_drives()
            .into_iter()
            .filter(|d| d.letter.eq_ignore_ascii_case(&letter))
            .map(|d| d.root)
            .collect();
        if targets.is_empty() {
            return 0;
        }
        let mut guard = engine().slots.write().unwrap();
        let mut removed = 0usize;
        for root in targets {
            if let Some(RootSlot::Ready(idx)) = guard.remove(&root) {
                removed += idx.entries.len();
            }
        }
        removed
    }

    fn covering_index(under: &Path) -> Option<Arc<RootIndex>> {
        let guard = engine().slots.read().unwrap();
        guard
            .iter()
            .filter_map(|(root, slot)| match slot {
                RootSlot::Ready(idx) if under.starts_with(root) => Some((root.as_os_str().len(), idx.clone())),
                _ => None,
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, idx)| idx)
    }

    pub fn search(query: &str, under: &Path, include_hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
        let idx = covering_index(under)?;
        let matcher = Matcher::new(query);
        let cap = if max == 0 { usize::MAX } else { max };
        let exact_root = under == idx.root;

        let mut found: Vec<PathBuf> = if idx.entries.len() > 2000 {
            idx.entries
                .par_iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    if (!include_hidden && e.hidden) || !matcher.is_match(&e.name) {
                        return None;
                    }
                    let path = idx.build_path(i as u32);
                    if !exact_root && !path.starts_with(under) {
                        return None;
                    }
                    Some(path)
                })
                .collect()
        } else {
            let mut v = Vec::new();
            for (i, e) in idx.entries.iter().enumerate() {
                if (!include_hidden && e.hidden) || !matcher.is_match(&e.name) {
                    continue;
                }
                let path = idx.build_path(i as u32);
                if exact_root || path.starts_with(under) {
                    v.push(path);
                    if v.len() >= cap {
                        break;
                    }
                }
            }
            v
        };
        if found.len() > cap {
            found.truncate(cap);
        }
        Some(found)
    }

    pub fn search_ranked(
        query: &str,
        under: &Path,
        include_hidden: bool,
        max: usize,
        rank: &(dyn Fn(&str) -> Option<i32> + Sync),
    ) -> Option<Vec<(i32, PathBuf)>> {
        let res = search_ranked_entries(query, under, include_hidden, false, max, rank)?;
        Some(res.into_iter().map(|(s, p, _)| (s, p)).collect())
    }

    pub fn search_ranked_entries(
        pattern: &str,
        under: &Path,
        include_hidden: bool,
        dirs_only: bool,
        max: usize,
        rank: &(dyn Fn(&str) -> Option<i32> + Sync),
    ) -> Option<Vec<(i32, PathBuf, bool)>> {
        let idx = covering_index(under)?;
        let matcher = Matcher::new(pattern);
        let cap = if max == 0 { usize::MAX } else { max };
        let exact_root = under == idx.root;

        let mut scored: Vec<(i32, PathBuf, bool)> = if idx.entries.len() > 2000 {
            idx.entries
                .par_iter()
                .enumerate()
                .filter_map(|(i, e)| {
                    if (dirs_only && !e.is_dir) || (!include_hidden && e.hidden) || !matcher.is_match(&e.name) {
                        return None;
                    }
                    let s = rank(&e.name)?;
                    let path = idx.build_path(i as u32);
                    if !exact_root && !path.starts_with(under) {
                        return None;
                    }
                    Some((s, path, e.is_dir))
                })
                .collect()
        } else {
            let mut v = Vec::new();
            for (i, e) in idx.entries.iter().enumerate() {
                if (dirs_only && !e.is_dir) || (!include_hidden && e.hidden) || !matcher.is_match(&e.name) {
                    continue;
                }
                let Some(s) = rank(&e.name) else { continue };
                let path = idx.build_path(i as u32);
                if exact_root || path.starts_with(under) {
                    v.push((s, path, e.is_dir));
                }
            }
            v
        };

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        if scored.len() > cap {
            scored.truncate(cap);
        }
        Some(scored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-linux-search-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn run_search_supports_substring_turkish_glob_ext_hidden_cap_and_cancel() {
        let d = scratch("live");
        fs::create_dir_all(d.join("sub/.hidden_dir")).unwrap();
        fs::write(d.join("sub/Şarkı_Listesi.txt"), b"1").unwrap();
        fs::write(d.join("sub/report_alpha.rs"), b"2").unwrap();
        fs::write(d.join("sub/report_beta.rs"), b"3").unwrap();
        fs::write(d.join("sub/.secret.txt"), b"4").unwrap();
        fs::write(d.join("sub/.hidden_dir/inside.txt"), b"5").unwrap();

        // Turkish fold match: "sarki" finds "Şarkı_Listesi.txt"
        let mut hits = Vec::new();
        let st = run_search(
            &SearchQuery { root: d.clone(), pattern: "sarki".into(), include_hidden: false, max_results: 50 },
            &|| false,
            &mut |b| hits.extend(b),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name.as_ref(), "Şarkı_Listesi.txt");
        assert!(st.dirs_scanned >= 2 && !st.truncated && !st.cancelled);

        // Hidden excluded by default, included when flag set
        let mut hid_hits = Vec::new();
        run_search(
            &SearchQuery { root: d.clone(), pattern: ".txt".into(), include_hidden: false, max_results: 50 },
            &|| false,
            &mut |b| hid_hits.extend(b),
        )
        .unwrap();
        assert_eq!(hid_hits.len(), 1);

        let mut all_txt = Vec::new();
        run_search(
            &SearchQuery { root: d.clone(), pattern: "ext:txt".into(), include_hidden: true, max_results: 50 },
            &|| false,
            &mut |b| all_txt.extend(b),
        )
        .unwrap();
        assert_eq!(all_txt.len(), 3);

        // Glob + max_results cap
        let mut capped = Vec::new();
        let st_cap = run_search(
            &SearchQuery { root: d.clone(), pattern: "report_*.rs".into(), include_hidden: false, max_results: 1 },
            &|| false,
            &mut |b| capped.extend(b),
        )
        .unwrap();
        assert_eq!(capped.len(), 1);
        assert!(st_cap.truncated);

        // Cancel immediately
        let st_cancel = run_search(
            &SearchQuery { root: d.clone(), pattern: "*".into(), include_hidden: false, max_results: 50 },
            &|| true,
            &mut |_| {},
        )
        .unwrap();
        assert!(st_cancel.cancelled);

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn indexer_builds_searches_and_stops() {
        let d = scratch("indexer");
        fs::create_dir_all(d.join("projects/rust")).unwrap();
        fs::write(d.join("projects/rust/main.rs"), b"fn main() {}").unwrap();
        fs::write(d.join("projects/notes.md"), b"hi").unwrap();
        fs::write(d.join(".dotfile"), b"hidden").unwrap();

        indexer_impl::start(vec![d.clone()], d.join("idx_store"));
        assert!(indexer_impl::running());

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let st = indexer_impl::status();
            if st.iter().any(|(r, s, _, _)| *r == d && *s == crate::indexer::State::Ready) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let hits = indexer_impl::search("main", &d, false, 10).unwrap();
        assert_eq!(hits, vec![d.join("projects/rust/main.rs")]);

        let dirs_only = indexer_impl::search_ranked_entries("", &d, false, true, 10, &|_| Some(10)).unwrap();
        assert_eq!(dirs_only.len(), 2);
        assert!(dirs_only.iter().all(|(_, _, is_dir)| *is_dir));

        indexer_impl::stop();
        assert!(!indexer_impl::running());
        assert!(indexer_impl::search("main", &d, false, 10).is_none());

        let _ = fs::remove_dir_all(&d);
    }
}
