// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::RefCell;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use libadwaita::glib;
use libadwaita::glib::subclass::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Type,
}

#[derive(Clone, Debug, Default)]
pub struct EntryData {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub size: u64,
    pub modified_ms: i64,
    pub icon_name: String,
    pub size_text: String,
    pub date_text: String,
    pub type_text: String,
    pub trash_key: Option<String>,
    pub trash_orig_loc: Option<String>,
    pub archive_inner: Option<String>,
}

impl EntryData {
    pub fn from_fs_entry(parent: &Path, entry: &rf_core::Entry) -> Self {
        let name = entry.shown().to_string();
        let path = parent.join(entry.name.as_ref());
        let is_dir = entry.is_dir();
        let is_hidden = name.starts_with('.') || (entry.attrs & rf_core::attrs::HIDDEN != 0);
        let ext = entry.ext.as_ref();
        Self {
            icon_name: icon_for_entry(is_dir, &name, ext).to_string(),
            size_text: if is_dir { "—".to_string() } else { format_size(entry.size) },
            date_text: format_date(entry.modified_ms),
            type_text: type_label(is_dir, ext),
            name,
            path,
            is_dir,
            is_symlink: entry.link,
            is_hidden,
            size: entry.size,
            modified_ms: entry.modified_ms,
            trash_key: None,
            trash_orig_loc: None,
            archive_inner: None,
        }
    }

    pub fn from_recycle(item: &rf_linux::recycle::RecycleItem) -> Self {
        let ext = Path::new(&item.name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        Self {
            icon_name: icon_for_entry(item.is_dir, &item.name, &ext).to_string(),
            size_text: if item.is_dir { "—".to_string() } else { format_size(item.size) },
            date_text: format_date(item.deleted_ms),
            type_text: type_label(item.is_dir, &ext),
            name: item.name.clone(),
            path: PathBuf::from(&item.parsing_path),
            is_dir: item.is_dir,
            is_symlink: false,
            is_hidden: false,
            size: item.size,
            modified_ms: item.deleted_ms,
            trash_key: Some(item.parsing_path.clone()),
            trash_orig_loc: Some(item.original_location.clone()),
            archive_inner: None,
        }
    }

    pub fn is_virtual(&self) -> bool {
        self.trash_key.is_some() || self.archive_inner.is_some()
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FileItem {
        pub data: RefCell<EntryData>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileItem {
        const NAME: &'static str = "RusFilesFileItem";
        type Type = super::FileItem;
    }

    impl ObjectImpl for FileItem {}
}

glib::wrapper! {
    pub struct FileItem(ObjectSubclass<imp::FileItem>);
}

impl FileItem {
    pub fn new(data: EntryData) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().data.borrow_mut() = data;
        obj
    }

    pub fn data(&self) -> std::cell::Ref<'_, EntryData> {
        self.imp().data.borrow()
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut val = bytes as f64;
    let mut unit = 0usize;
    while val >= 1024.0 && unit + 1 < UNITS.len() {
        val /= 1024.0;
        unit += 1;
    }
    if val >= 100.0 {
        format!("{val:.0} {}", UNITS[unit])
    } else {
        format!("{val:.1} {}", UNITS[unit])
    }
}

pub fn format_date(ms: i64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    let Some(dt) = chrono::DateTime::from_timestamp_millis(ms) else {
        return "—".to_string();
    };
    let local: chrono::DateTime<chrono::Local> = dt.into();
    local.format("%Y-%m-%d %H:%M").to_string()
}

pub fn type_label(is_dir: bool, ext: &str) -> String {
    if is_dir {
        "Folder".to_string()
    } else if ext.is_empty() {
        "File".to_string()
    } else {
        format!("{} file", ext.to_ascii_uppercase())
    }
}

pub fn icon_for_entry(is_dir: bool, name: &str, ext: &str) -> &'static str {
    if is_dir {
        return match name.to_ascii_lowercase().as_str() {
            "downloads" => "folder-download",
            "documents" => "folder-documents",
            "pictures" | "photos" => "folder-pictures",
            "music" | "audio" => "folder-music",
            "videos" | "movies" => "folder-videos",
            "desktop" => "user-desktop",
            "public" => "folder-publicshare",
            "templates" => "folder-templates",
            _ => "folder",
        };
    }
    let lower_ext = if ext.is_empty() {
        name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
    } else {
        ext.to_ascii_lowercase()
    };
    match lower_ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "avif" | "jxl" => "image-x-generic",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" => "video-x-generic",
        "mp3" | "flac" | "ogg" | "wav" | "opus" | "m4a" | "aac" => "audio-x-generic",
        "zip" | "7z" | "tar" | "gz" | "xz" | "zst" | "bz2" | "rar" | "iso" | "tgz" | "jar" | "apk" => "package-x-generic",
        "pdf" => "application-pdf",
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "hpp" | "go" | "java" | "kt" | "swift" | "sh" | "toml" | "json" | "yaml" | "yml" | "xml" | "html" | "css" | "sql" => {
            "text-x-script"
        }
        "csv" | "xlsx" | "ods" => "x-office-spreadsheet",
        "pptx" | "odp" => "x-office-presentation",
        "doc" | "docx" | "odt" | "rtf" => "x-office-document",
        "txt" | "md" | "log" => "text-x-generic",
        "appimage" | "run" | "bin" | "deb" | "rpm" | "flatpak" => "application-x-executable",
        _ => "text-x-generic",
    }
}

pub fn is_previewable_image(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "avif"
    )
}

pub fn is_previewable_text(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if matches!(
        ext.as_str(),
        "txt" | "md" | "log" | "csv" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp"
            | "h" | "hpp" | "go" | "java" | "kt" | "swift" | "sh" | "bash" | "zsh" | "fish"
            | "toml" | "json" | "yaml" | "yml" | "xml" | "html" | "css" | "scss" | "sql"
            | "ini" | "conf" | "cfg" | "desktop" | "service" | "nix" | "lock" | "diff" | "patch"
    ) {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    matches!(
        name.as_str(),
        "makefile" | "dockerfile" | "readme" | "license" | "cargo.lock" | "agents.md" | ".gitignore"
    )
}

/// Natural human filename comparison: numeric runs compare by value (`file2` < `file10`),
/// non-numeric segments compare case-insensitively, exact comparison breaks ties.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0usize;
    let mut j = 0usize;

    while i < ab.len() && j < bb.len() {
        let ac = ab[i];
        let bc = bb[j];
        if ac.is_ascii_digit() && bc.is_ascii_digit() {
            let mut ai = i;
            let mut bi = j;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            while bi < bb.len() && bb[bi].is_ascii_digit() {
                bi += 1;
            }
            let a_trim = ab[i..ai].iter().position(|&c| c != b'0').map_or(ai, |p| i + p);
            let b_trim = bb[j..bi].iter().position(|&c| c != b'0').map_or(bi, |p| j + p);
            let a_sig = &ab[a_trim..ai];
            let b_sig = &bb[b_trim..bi];
            match a_sig.len().cmp(&b_sig.len()).then_with(|| a_sig.cmp(b_sig)) {
                Ordering::Equal => {
                    // More leading zeros comes after fewer leading zeros only if same value
                    match (ai - i).cmp(&(bi - j)) {
                        Ordering::Equal => {
                            i = ai;
                            j = bi;
                        }
                        non_eq => return non_eq,
                    }
                }
                non_eq => return non_eq,
            }
        } else {
            let ca = ac.to_ascii_lowercase();
            let cb = bc.to_ascii_lowercase();
            match ca.cmp(&cb) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                non_eq => return non_eq,
            }
        }
    }
    ab.len().cmp(&bb.len()).then_with(|| a.cmp(b))
}

pub fn sort_entries(entries: &mut [EntryData], key: SortKey, desc: bool) {
    entries.sort_by(|a, b| {
        let dir_ord = b.is_dir.cmp(&a.is_dir);
        if dir_ord != Ordering::Equal {
            return dir_ord;
        }
        let ord = match key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::Size => a.size.cmp(&b.size).then_with(|| natural_cmp(&a.name, &b.name)),
            SortKey::Modified => a.modified_ms.cmp(&b.modified_ms).then_with(|| natural_cmp(&a.name, &b.name)),
            SortKey::Type => a
                .type_text
                .to_ascii_lowercase()
                .cmp(&b.type_text.to_ascii_lowercase())
                .then_with(|| natural_cmp(&a.name, &b.name)),
        };
        if desc { ord.reverse() } else { ord }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_and_icon_helpers() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(10 * 1024 * 1024), "10.0 MB");
        assert_eq!(icon_for_entry(true, "src", ""), "folder");
        assert_eq!(icon_for_entry(true, "Downloads", ""), "folder-download");
        assert_eq!(icon_for_entry(true, "Pictures", ""), "folder-pictures");
        assert_eq!(icon_for_entry(false, "main.rs", "rs"), "text-x-script");
        assert_eq!(icon_for_entry(false, "backup.tar.zst", "zst"), "package-x-generic");
        assert_eq!(icon_for_entry(false, "report.pdf", "pdf"), "application-pdf");
    }

    #[test]
    fn natural_sort_orders_numbers_humanly() {
        assert_eq!(natural_cmp("file2.txt", "file10.txt"), Ordering::Less);
        assert_eq!(natural_cmp("v1.2", "v1.10"), Ordering::Less);
        assert_eq!(natural_cmp("Alpha", "beta"), Ordering::Less);
    }

    #[test]
    fn sort_keeps_folders_first() {
        let mut items = vec![
            EntryData { name: "file10.txt".into(), is_dir: false, size: 100, ..Default::default() },
            EntryData { name: "zeta".into(), is_dir: true, ..Default::default() },
            EntryData { name: "alpha".into(), is_dir: true, ..Default::default() },
            EntryData { name: "file2.txt".into(), is_dir: false, size: 20, ..Default::default() },
        ];
        sort_entries(&mut items, SortKey::Name, false);
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "zeta", "file2.txt", "file10.txt"]
        );
        sort_entries(&mut items, SortKey::Size, true);
        assert!(items[0].is_dir && items[1].is_dir);
        assert_eq!(items[2].name, "file10.txt");
    }
}
