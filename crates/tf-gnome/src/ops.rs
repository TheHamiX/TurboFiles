// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use rf_linux::drives::Drive;
use rf_linux::fastcopy::{Conflict, Resolve};
use rf_linux::fileops::{Tracker, Transfer};
use rf_linux::search::SearchQuery;

use crate::model::{EntryData, format_date, format_size, icon_for_entry, type_label};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    Dir(PathBuf),
    Recent,
    Starred,
    Trash,
    Archive { file: PathBuf, inner: String },
    Search { root: PathBuf, query: String },
}

impl Location {
    pub fn title(&self) -> String {
        match self {
            Location::Dir(p) => {
                if p == Path::new("/") {
                    "/".to_string()
                } else {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.display().to_string())
                }
            }
            Location::Recent => "Recent".to_string(),
            Location::Starred => "Starred".to_string(),
            Location::Trash => "Trash".to_string(),
            Location::Archive { file, inner } => {
                let base = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into());
                if inner.is_empty() {
                    base
                } else {
                    inner.rsplit('/').next().unwrap_or(&base).to_string()
                }
            }
            Location::Search { query, .. } => format!("Search: {query}"),
        }
    }

    pub fn address_text(&self) -> String {
        match self {
            Location::Dir(p) => p.display().to_string(),
            Location::Recent => "recent:///".to_string(),
            Location::Starred => "starred:///".to_string(),
            Location::Trash => "trash:///".to_string(),
            Location::Archive { file, inner } => {
                if inner.is_empty() {
                    file.display().to_string()
                } else {
                    format!("{}/{inner}", file.display())
                }
            }
            Location::Search { root, query } => format!("search://{query} @ {}", root.display()),
        }
    }

    pub fn dir_path(&self) -> Option<&Path> {
        match self {
            Location::Dir(p) => Some(p.as_path()),
            Location::Search { root, .. } => Some(root.as_path()),
            _ => None,
        }
    }
}

pub enum ListMsg {
    Batch { gen_id: u64, items: Vec<EntryData> },
    Done { gen_id: u64, elapsed_ms: f64, error: Option<String> },
}

pub enum OpMsg {
    Progress { fraction: f64, label: String },
    Done { ok: bool, message: String },
}

pub type ClipboardState = Rc<RefCell<Option<(Transfer, Vec<PathBuf>)>>>;

pub fn load_drives() -> Vec<Drive> {
    rf_linux::drives::list_drives()
}

pub fn trash_item_count() -> Option<bool> {
    rf_linux::recycle::is_full()
}

pub fn spawn_load_location(
    loc: Location,
    gen_id: u64,
    show_hidden: bool,
    cancel: Arc<AtomicBool>,
    tx: mpsc::Sender<ListMsg>,
) {
    std::thread::spawn(move || {
        let t0 = Instant::now();
        match loc {
            Location::Dir(dir) => {
                let res = rf_linux::listing::list_dir(
                    &dir,
                    4096,
                    &|| cancel.load(Ordering::Relaxed),
                    &mut |batch| {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let mut mapped = Vec::with_capacity(batch.len());
                        for e in &batch {
                            let item = EntryData::from_fs_entry(&dir, e);
                            if !show_hidden && item.is_hidden {
                                continue;
                            }
                            mapped.push(item);
                        }
                        if !mapped.is_empty() {
                            let _ = tx.send(ListMsg::Batch { gen_id, items: mapped });
                        }
                    },
                );
                let error = res.err().map(|e| format!("{e:?}"));
                let _ = tx.send(ListMsg::Done {
                    gen_id,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    error,
                });
            }
            Location::Recent => {
                let items = load_recent_entries(show_hidden);
                if !items.is_empty() {
                    let _ = tx.send(ListMsg::Batch { gen_id, items });
                }
                let _ = tx.send(ListMsg::Done {
                    gen_id,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    error: None,
                });
            }
            Location::Starred => {
                let starred = crate::settings::RusSettings::load().starred;
                let items = load_entries_from_paths(&starred);
                if !items.is_empty() {
                    let _ = tx.send(ListMsg::Batch { gen_id, items });
                }
                let _ = tx.send(ListMsg::Done {
                    gen_id,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    error: None,
                });
            }
            Location::Trash => match rf_linux::recycle::list() {
                Ok(items) => {
                    let mapped: Vec<EntryData> = items.iter().map(EntryData::from_recycle).collect();
                    if !mapped.is_empty() {
                        let _ = tx.send(ListMsg::Batch { gen_id, items: mapped });
                    }
                    let _ = tx.send(ListMsg::Done {
                        gen_id,
                        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        error: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(ListMsg::Done {
                        gen_id,
                        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        error: Some(format!("{e:#}")),
                    });
                }
            },
            Location::Archive { file, inner } => match list_archive_level(&file, &inner) {
                Ok(items) => {
                    if !items.is_empty() {
                        let _ = tx.send(ListMsg::Batch { gen_id, items });
                    }
                    let _ = tx.send(ListMsg::Done {
                        gen_id,
                        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        error: None,
                    });
                }
                Err(e) => {
                    let _ = tx.send(ListMsg::Done {
                        gen_id,
                        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                        error: Some(format!("{e:#}")),
                    });
                }
            },
            Location::Search { root, query } => {
                let q = SearchQuery {
                    root: root.clone(),
                    pattern: query,
                    include_hidden: show_hidden,
                    max_results: 5_000,
                };
                let res = rf_linux::search::search(&q, &|| cancel.load(Ordering::Relaxed), &mut |hits| {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let mapped: Vec<EntryData> = hits
                        .into_iter()
                        .map(|hit| {
                            let parent = hit.path.parent().unwrap_or(&root);
                            let mut item = EntryData::from_fs_entry(parent, &hit.entry);
                            item.path = hit.path;
                            item
                        })
                        .collect();
                    if !mapped.is_empty() {
                        let _ = tx.send(ListMsg::Batch { gen_id, items: mapped });
                    }
                });
                let error = res.err().map(|e| format!("{e:#}"));
                let _ = tx.send(ListMsg::Done {
                    gen_id,
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                    error,
                });
            }
        }
    });
}

fn load_entries_from_paths(paths: &[PathBuf]) -> Vec<EntryData> {
    let mut out = Vec::new();
    for p in paths {
        let (Some(parent), Some(name)) = (p.parent(), p.file_name().and_then(|n| n.to_str())) else {
            continue;
        };
        if let Ok(Some(entry)) = rf_linux::listing::stat_entry(parent, name) {
            out.push(EntryData::from_fs_entry(parent, &entry));
        }
    }
    out
}

/// Parses freedesktop `~/.local/share/recently-used.xbel` for `file://` bookmarks.
fn load_recent_entries(show_hidden: bool) -> Vec<EntryData> {
    let Some(data_dir) = dirs::data_dir() else {
        return Vec::new();
    };
    let xbel = data_dir.join("recently-used.xbel");
    let Ok(text) = std::fs::read_to_string(&xbel) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for part in text.split("href=\"file://").skip(1) {
        let Some((raw_uri, _)) = part.split_once('"') else { continue };
        let decoded = percent_decode(raw_uri);
        let path = PathBuf::from(decoded);
        if !show_hidden
            && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        if seen.insert(path.clone()) && path.exists() {
            paths.push(path);
            if paths.len() >= 250 {
                break;
            }
        }
    }
    paths.reverse();
    load_entries_from_paths(&paths)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn list_archive_level(archive: &Path, inner: &str) -> anyhow::Result<Vec<EntryData>> {
    let entries = rf_archive::list(archive)?;
    let prefix = if inner.is_empty() {
        String::new()
    } else {
        format!("{}/", inner.trim_matches('/'))
    };

    let mut dirs: BTreeMap<String, i64> = BTreeMap::new();
    let mut files: Vec<EntryData> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();

    for e in entries {
        let clean = e.path.trim_start_matches("./").trim_matches('/');
        if clean.is_empty() {
            continue;
        }
        let Some(rest) = clean.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        if let Some((dir_name, _)) = rest.split_once('/') {
            dirs.entry(dir_name.to_string()).or_insert(e.modified_ms);
        } else if e.is_dir {
            dirs.entry(rest.to_string()).or_insert(e.modified_ms);
        } else if seen_files.insert(rest.to_string()) {
            let ext = Path::new(rest)
                .extension()
                .and_then(|x| x.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let full_inner = if prefix.is_empty() {
                rest.to_string()
            } else {
                format!("{prefix}{rest}")
            };
            files.push(EntryData {
                name: rest.to_string(),
                path: archive.to_path_buf(),
                is_dir: false,
                is_symlink: false,
                is_hidden: rest.starts_with('.'),
                size: e.size,
                modified_ms: e.modified_ms,
                icon_name: icon_for_entry(false, rest, &ext).to_string(),
                size_text: format_size(e.size),
                date_text: format_date(e.modified_ms),
                type_text: type_label(false, &ext),
                trash_key: None,
                trash_orig_loc: None,
                archive_inner: Some(full_inner),
            });
        }
    }

    let mut out = Vec::with_capacity(dirs.len() + files.len());
    for (dir_name, mtime) in dirs {
        let full_inner = if prefix.is_empty() {
            dir_name.clone()
        } else {
            format!("{prefix}{dir_name}")
        };
        out.push(EntryData {
            icon_name: icon_for_entry(true, &dir_name, "").to_string(),
            name: dir_name,
            path: archive.to_path_buf(),
            is_dir: true,
            is_symlink: false,
            is_hidden: false,
            size: 0,
            modified_ms: mtime,
            size_text: "—".to_string(),
            date_text: format_date(mtime),
            type_text: "Folder".to_string(),
            trash_key: None,
            trash_orig_loc: None,
            archive_inner: Some(full_inner),
        });
    }
    out.extend(files);
    Ok(out)
}

pub fn spawn_transfer(kind: Transfer, sources: Vec<PathBuf>, dest_dir: PathBuf, tx: mpsc::Sender<OpMsg>) {
    std::thread::spawn(move || {
        let verb = if kind == Transfer::Move { "Moving" } else { "Copying" };
        let tx_prog = tx.clone();
        let mut tracker = Tracker::new(
            Box::new(move |done, total, name| {
                let frac = if total > 0 { (done as f64 / total as f64).clamp(0.0, 1.0) } else { 0.0 };
                let label = match name {
                    Some(n) => format!("{verb} {done}/{total}: {n}"),
                    None => format!("{verb} {done}/{total}"),
                };
                let _ = tx_prog.send(OpMsg::Progress { fraction: frac, label });
            }),
            Arc::new(AtomicBool::new(false)),
        );
        tracker.ask = Some(Box::new(|conflicts: &[Conflict]| {
            Some(vec![Resolve::KeepBoth; conflicts.len()])
        }));
        let count = sources.len();
        match rf_linux::fastcopy::transfer(kind, &sources, &dest_dir, Arc::new(tracker)) {
            Ok(true) => {
                let word = if kind == Transfer::Move { "Moved" } else { "Copied" };
                let _ = tx.send(OpMsg::Done {
                    ok: true,
                    message: format!("{word} {count} item(s)"),
                });
            }
            Ok(false) => {
                let _ = tx.send(OpMsg::Done {
                    ok: false,
                    message: "Operation cancelled".to_string(),
                });
            }
            Err(e) => {
                let _ = tx.send(OpMsg::Done {
                    ok: false,
                    message: format!("Transfer failed: {e:#}"),
                });
            }
        }
    });
}

pub fn spawn_delete(paths: Vec<PathBuf>, permanent: bool, tx: mpsc::Sender<OpMsg>) {
    std::thread::spawn(move || {
        let count = paths.len();
        let res = if permanent {
            let tx_prog = tx.clone();
            let tracker = Arc::new(Tracker::new(
                Box::new(move |done, total, name| {
                    let frac = if total > 0 { (done as f64 / total as f64).clamp(0.0, 1.0) } else { 0.0 };
                    let label = match name {
                        Some(n) => format!("Deleting {done}/{total}: {n}"),
                        None => format!("Deleting {done}/{total}"),
                    };
                    let _ = tx_prog.send(OpMsg::Progress { fraction: frac, label });
                }),
                Arc::new(AtomicBool::new(false)),
            ));
            let threads = rf_linux::fastdelete::threads_for(&paths);
            rf_linux::fastdelete::delete_permanent(&paths, tracker, threads)
        } else {
            rf_linux::fileops::delete(&paths, false)
        };
        match res {
            Ok(true) => {
                let msg = if permanent {
                    format!("Permanently deleted {count} item(s)")
                } else {
                    format!("Moved {count} item(s) to Trash")
                };
                let _ = tx.send(OpMsg::Done { ok: true, message: msg });
            }
            Ok(false) => {
                let _ = tx.send(OpMsg::Done {
                    ok: false,
                    message: "Delete cancelled".to_string(),
                });
            }
            Err(e) => {
                let _ = tx.send(OpMsg::Done {
                    ok: false,
                    message: format!("Delete failed: {e:#}"),
                });
            }
        }
    });
}

pub fn spawn_extract_archive(archive: PathBuf, dest_dir: PathBuf, tx: mpsc::Sender<OpMsg>) {
    std::thread::spawn(move || {
        let tx_prog = tx.clone();
        let res = rf_archive::extract_smart_with(
            &archive,
            &dest_dir,
            &rf_archive::Options::default(),
            &mut |p| {
                let frac = if p.total_bytes > 0 {
                    (p.done_bytes as f64 / p.total_bytes as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let _ = tx_prog.send(OpMsg::Progress {
                    fraction: frac,
                    label: format!("Extracting: {}", p.current),
                });
            },
            &|| false,
        );
        match res {
            Ok((stats, out_dir)) => {
                let name = out_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let _ = tx.send(OpMsg::Done {
                    ok: true,
                    message: format!("Extracted {} file(s) into {name}", stats.files),
                });
            }
            Err(e) => {
                let _ = tx.send(OpMsg::Done {
                    ok: false,
                    message: format!("Extraction failed: {e:#}"),
                });
            }
        }
    });
}

pub fn spawn_compress_archive(
    sources: Vec<PathBuf>,
    dest_archive: PathBuf,
    format: rf_archive::Format,
    level: u32,
    tx: mpsc::Sender<OpMsg>,
) {
    std::thread::spawn(move || {
        let tx_prog = tx.clone();
        let res = rf_archive::compress(
            &sources,
            &dest_archive,
            format,
            level,
            &mut |p| {
                let frac = if p.total_bytes > 0 {
                    (p.done_bytes as f64 / p.total_bytes as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let _ = tx_prog.send(OpMsg::Progress {
                    fraction: frac,
                    label: format!("Compressing: {}", p.current),
                });
            },
            &|| false,
        );
        match res {
            Ok(stats) => {
                let name = stats
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "archive".into());
                let _ = tx.send(OpMsg::Done {
                    ok: true,
                    message: format!("Created {name} ({})", format_size(stats.archive_bytes)),
                });
            }
            Err(e) => {
                let _ = tx.send(OpMsg::Done {
                    ok: false,
                    message: format!("Compression failed: {e:#}"),
                });
            }
        }
    });
}
