// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::RefCell;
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
        return "folder-symbolic";
    }
    let lower_ext = if ext.is_empty() {
        name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
    } else {
        ext.to_ascii_lowercase()
    };
    match lower_ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "avif" | "jxl" => "image-x-generic-symbolic",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" => "video-x-generic-symbolic",
        "mp3" | "flac" | "ogg" | "wav" | "opus" | "m4a" | "aac" => "audio-x-generic-symbolic",
        "zip" | "7z" | "tar" | "gz" | "xz" | "zst" | "bz2" | "rar" | "iso" | "tgz" => "package-x-generic-symbolic",
        "pdf" => "x-office-document-symbolic",
        "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "hpp" | "go" | "java" | "sh" | "toml" | "json" | "yaml" | "yml" | "xml" | "html" | "css" => {
            "text-x-script-symbolic"
        }
        "txt" | "md" | "log" | "csv" => "text-x-generic-symbolic",
        "appimage" | "run" | "bin" | "deb" | "rpm" => "application-x-executable-symbolic",
        _ => "text-x-generic-symbolic",
    }
}

pub fn sort_entries(entries: &mut [EntryData], key: SortKey, desc: bool) {
    entries.sort_by(|a, b| {
        let dir_ord = b.is_dir.cmp(&a.is_dir);
        if dir_ord != std::cmp::Ordering::Equal {
            return dir_ord;
        }
        let ord = match key {
            SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)),
            SortKey::Size => a.size.cmp(&b.size).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            SortKey::Modified => a.modified_ms.cmp(&b.modified_ms).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            SortKey::Type => a.type_text.cmp(&b.type_text).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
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
        assert_eq!(icon_for_entry(true, "src", ""), "folder-symbolic");
        assert_eq!(icon_for_entry(false, "main.rs", "rs"), "text-x-script-symbolic");
        assert_eq!(icon_for_entry(false, "backup.tar.zst", "zst"), "package-x-generic-symbolic");
    }

    #[test]
    fn sort_keeps_folders_first() {
        let mut items = vec![
            EntryData { name: "b.txt".into(), is_dir: false, size: 100, ..Default::default() },
            EntryData { name: "zeta".into(), is_dir: true, ..Default::default() },
            EntryData { name: "alpha".into(), is_dir: true, ..Default::default() },
            EntryData { name: "a.txt".into(), is_dir: false, size: 20, ..Default::default() },
        ];
        sort_entries(&mut items, SortKey::Name, false);
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "zeta", "a.txt", "b.txt"]
        );
        sort_entries(&mut items, SortKey::Size, true);
        assert!(items[0].is_dir && items[1].is_dir);
        assert_eq!(items[2].name, "b.txt");
    }
}
