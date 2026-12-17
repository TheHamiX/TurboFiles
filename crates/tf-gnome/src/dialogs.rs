// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use libadwaita as adw;
use adw::prelude::*;
use adw::{gio, glib, gtk};

use crate::model::{EntryData, format_date, format_size, icon_for_entry};

fn resolve_unix_name(file: &str, id: u32) -> String {
    let id_str = id.to_string();
    if let Ok(text) = std::fs::read_to_string(file) {
        for line in text.lines() {
            let mut parts = line.split(':');
            if let (Some(name), _, Some(uid)) = (parts.next(), parts.next(), parts.next())
                && uid == id_str
            {
                return name.to_string();
            }
        }
    }
    id_str
}

fn format_mode(mode: u32) -> String {
    let tri = |shift: u32| -> [char; 3] {
        [
            if (mode >> (shift + 2)) & 1 != 0 { 'r' } else { '-' },
            if (mode >> (shift + 1)) & 1 != 0 { 'w' } else { '-' },
            if (mode >> shift) & 1 != 0 { 'x' } else { '-' },
        ]
    };
    let u = tri(6);
    let g = tri(3);
    let o = tri(0);
    format!(
        "{}{}{}{}{}{}{}{}{:} ({:04o})",
        u[0], u[1], u[2], g[0], g[1], g[2], o[0], o[1], o[2],
        mode & 0o7777
    )
}

pub fn show_properties(
    parent: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    path: PathBuf,
    on_changed: Rc<dyn Fn()>,
) {
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) => {
            toast_overlay.add_toast(adw::Toast::new(&format!("Cannot inspect item: {e}")));
            return;
        }
    };

    let dialog = adw::PreferencesDialog::builder()
        .title("Properties")
        .build();

    let page = adw::PreferencesPage::new();

    let general = adw::PreferencesGroup::builder()
        .title("General")
        .build();

    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let location = path.parent().map(|p| p.display().to_string()).unwrap_or_else(|| "/".to_string());
    let kind = if meta.file_type().is_symlink() {
        "Symbolic link"
    } else if meta.is_dir() {
        "Folder"
    } else {
        "File"
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let add_kv = |group: &adw::PreferencesGroup, title: &str, value: &str| {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(value)
            .subtitle_selectable(true)
            .build();
        row.add_css_class("property");
        group.add(&row);
        row
    };

    add_kv(&general, "Name", &name);
    add_kv(&general, "Type", kind);
    add_kv(&general, "Location", &location);
    if meta.is_dir() && !meta.file_type().is_symlink() {
        let size_row = add_kv(&general, "Contents", "Calculating…");
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_dlg = cancel.clone();
        dialog.connect_closed(move |_| cancel_dlg.store(true, Ordering::Relaxed));
        let (tx, rx) = mpsc::channel();
        let dir_bg = path.clone();
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            if let Ok(fs) = rf_linux::foldersize::folder_size(
                &dir_bg,
                &|| cancel.load(Ordering::Relaxed),
                &mut |partial| {
                    if last.elapsed() >= Duration::from_millis(80) {
                        last = std::time::Instant::now();
                        let _ = tx.send((*partial, false));
                    }
                },
            ) {
                let _ = tx.send((fs, true));
            }
        });
        let row_ref = size_row.clone();
        glib::timeout_add_local(Duration::from_millis(35), move || {
            let mut latest = None;
            let mut done = false;
            while let Ok((fs, d)) = rx.try_recv() {
                latest = Some(fs);
                if d {
                    done = true;
                }
            }
            if let Some(fs) = latest {
                row_ref.set_subtitle(&format!(
                    "{} ({} files, {} subfolders)",
                    format_size(fs.bytes),
                    fs.files,
                    fs.dirs
                ));
            }
            if done || row_ref.root().is_none() {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    } else if !meta.is_dir() {
        add_kv(&general, "Size", &format!("{} ({} bytes)", format_size(meta.len()), meta.len()));
    }
    add_kv(&general, "Modified", &format_date(mtime_ms));
    if meta.file_type().is_symlink()
        && let Ok(target) = std::fs::read_link(&path)
    {
        add_kv(&general, "Link Target", &target.display().to_string());
    }

    page.add(&general);

    // Permissions & Ownership
    let perms_group = adw::PreferencesGroup::builder()
        .title("Permissions & Ownership")
        .build();

    let owner = resolve_unix_name("/etc/passwd", meta.uid());
    let group_name = resolve_unix_name("/etc/group", meta.gid());
    add_kv(&perms_group, "Owner", &format!("{owner}:{group_name}"));

    let current_mode = Rc::new(Cell::new(meta.mode() & 0o7777));
    let mode_row = adw::ActionRow::builder()
        .title("Mode")
        .subtitle(&format_mode(current_mode.get()))
        .build();
    mode_row.add_css_class("property");
    perms_group.add(&mode_row);

    let is_symlink = meta.file_type().is_symlink();
    if !is_symlink && !meta.is_dir() {
        let exec_switch = adw::SwitchRow::builder()
            .title("Executable")
            .subtitle("Allow executing file as a program")
            .active((current_mode.get() & 0o111) != 0)
            .build();
        let path_exec = path.clone();
        let mode_cell = current_mode.clone();
        let mode_row_ref = mode_row.clone();
        let toast_ref = toast_overlay.clone();
        let on_changed_ref = on_changed.clone();
        let guard = Rc::new(Cell::new(false));
        let guard_ref = guard.clone();
        exec_switch.connect_active_notify(move |sw| {
            if guard_ref.get() {
                return;
            }
            let next = if sw.is_active() {
                mode_cell.get() | 0o111
            } else {
                mode_cell.get() & !0o111
            };
            match std::fs::set_permissions(&path_exec, std::fs::Permissions::from_mode(next)) {
                Ok(()) => {
                    mode_cell.set(next);
                    mode_row_ref.set_subtitle(&format_mode(next));
                    on_changed_ref();
                }
                Err(e) => {
                    guard_ref.set(true);
                    sw.set_active(!sw.is_active());
                    guard_ref.set(false);
                    toast_ref.add_toast(adw::Toast::new(&format!("chmod failed: {e}")));
                }
            }
        });
        perms_group.add(&exec_switch);
    }

    if !is_symlink {
        let scopes = [("Owner", 6u32), ("Group", 3u32), ("Others", 0u32)];
        for (scope_name, shift) in scopes {
            let row = adw::ActionRow::builder()
                .title(scope_name)
                .build();
            let box_btns = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .valign(gtk::Align::Center)
                .build();
            box_btns.add_css_class("linked");

            for (label, mask) in [("Read", 0o4u32), ("Write", 0o2u32), ("Exec", 0o1u32)] {
                let bit = mask << shift;
                let btn = gtk::ToggleButton::builder()
                    .label(label)
                    .active((current_mode.get() & bit) != 0)
                    .build();
                let path_b = path.clone();
                let mode_cell = current_mode.clone();
                let mode_row_ref = mode_row.clone();
                let toast_ref = toast_overlay.clone();
                let on_changed_ref = on_changed.clone();
                let guard = Rc::new(Cell::new(false));
                btn.connect_toggled(move |b| {
                    if guard.get() {
                        return;
                    }
                    let mut next = mode_cell.get();
                    if b.is_active() {
                        next |= bit;
                    } else {
                        next &= !bit;
                    }
                    match std::fs::set_permissions(&path_b, std::fs::Permissions::from_mode(next)) {
                        Ok(()) => {
                            mode_cell.set(next);
                            mode_row_ref.set_subtitle(&format_mode(next));
                            on_changed_ref();
                        }
                        Err(e) => {
                            guard.set(true);
                            b.set_active(!b.is_active());
                            guard.set(false);
                            toast_ref.add_toast(adw::Toast::new(&format!("chmod failed: {e}")));
                        }
                    }
                });
                box_btns.append(&btn);
            }
            row.add_suffix(&box_btns);
            perms_group.add(&row);
        }
    }

    page.add(&perms_group);
    dialog.add(&page);
    dialog.present(Some(parent));
}

pub fn show_text_prompt(
    parent: &adw::ApplicationWindow,
    heading: &str,
    initial: &str,
    confirm_label: &str,
    on_confirm: impl Fn(String) + 'static,
) {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("ok", confirm_label);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");

    let entry = gtk::Entry::builder()
        .text(initial)
        .activates_default(true)
        .hexpand(true)
        .build();
    dialog.set_extra_child(Some(&entry));

    let entry_clone = entry.clone();
    dialog.connect_response(None, move |_, resp| {
        if resp == "ok" {
            let text = entry_clone.text().trim().to_string();
            if !text.is_empty() {
                on_confirm(text);
            }
        }
    });
    dialog.present(Some(parent));
    entry.grab_focus();
}

pub fn show_confirm_destructive(
    parent: &adw::ApplicationWindow,
    heading: &str,
    body: &str,
    confirm_label: &str,
    on_confirm: impl Fn() + 'static,
) {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("confirm", confirm_label);
    dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, resp| {
        if resp == "confirm" {
            on_confirm();
        }
    });
    dialog.present(Some(parent));
}

pub fn show_compress_dialog(
    parent: &adw::ApplicationWindow,
    default_stem: &str,
    dest_dir: PathBuf,
    sources: Vec<PathBuf>,
    on_start: impl Fn(Vec<PathBuf>, PathBuf, rf_archive::Format, u32) + 'static,
) {
    let dialog = adw::Dialog::builder()
        .title("Create Archive")
        .content_width(440)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::builder().show_end_title_buttons(false).show_start_title_buttons(false).build();
    let btn_cancel = gtk::Button::builder().label("Cancel").build();
    let btn_create = gtk::Button::builder().label("Create").build();
    btn_create.add_css_class("suggested-action");
    header.pack_start(&btn_cancel);
    header.pack_end(&btn_create);
    toolbar.add_top_bar(&header);

    let group = adw::PreferencesGroup::builder()
        .title("Archive Settings")
        .description(&format!("Compressing {} selected item(s)", sources.len()))
        .margin_start(16)
        .margin_end(16)
        .margin_top(12)
        .margin_bottom(16)
        .build();

    let name_row = adw::EntryRow::builder()
        .title("Archive Name")
        .text(default_stem)
        .build();

    let formats = [
        rf_archive::Format::Zip,
        rf_archive::Format::TarZst,
        rf_archive::Format::TarGz,
        rf_archive::Format::SevenZ,
        rf_archive::Format::Tar,
    ];
    let fmt_labels = gtk::StringList::new(&[
        "ZIP (.zip) — Universal",
        "Zstandard (.tar.zst) — Fast & Compact",
        "Gzip Tarball (.tar.gz) — Linux Standard",
        "7-Zip (.7z) — High Ratio",
        "Uncompressed (.tar) — Instant Bundle",
    ]);
    let fmt_row = adw::ComboRow::builder()
        .title("Format")
        .model(&fmt_labels)
        .selected(0)
        .build();

    let lvl_labels = gtk::StringList::new(&["Fast (1)", "Balanced (5)", "Maximum (9)"]);
    let lvl_row = adw::ComboRow::builder()
        .title("Compression Level")
        .model(&lvl_labels)
        .selected(1)
        .build();

    group.add(&name_row);
    group.add(&fmt_row);
    group.add(&lvl_row);
    toolbar.set_content(Some(&group));
    dialog.set_child(Some(&toolbar));

    let dlg_c = dialog.clone();
    btn_cancel.connect_clicked(move |_| {
        dlg_c.close();
    });

    let dlg_ok = dialog.clone();
    let name_row_ok = name_row.clone();
    btn_create.connect_clicked(move |_| {
        let stem = name_row_ok.text().trim().to_string();
        if stem.is_empty() {
            return;
        }
        let fmt = formats.get(fmt_row.selected() as usize).copied().unwrap_or(rf_archive::Format::Zip);
        let level = match lvl_row.selected() {
            0 => 1,
            2 => 9,
            _ => 5,
        };
        let ext = fmt.extension();
        let filename = if stem.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
            stem
        } else {
            format!("{stem}.{ext}")
        };
        let archive_path = dest_dir.join(filename);
        dlg_ok.close();
        on_start(sources.clone(), archive_path, fmt, level);
    });

    dialog.present(Some(parent));
    name_row.grab_focus();
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CaseMode {
    Keep,
    Lower,
    Upper,
    Title,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NumberingMode {
    None,
    OneDigit,
    TwoDigits,
    ThreeDigits,
}

pub fn compute_bulk_names(
    items: &[(String, bool)],
    find: &str,
    replace: &str,
    prefix: &str,
    suffix: &str,
    numbering: NumberingMode,
    case_mode: CaseMode,
) -> Vec<String> {
    items
        .iter()
        .enumerate()
        .map(|(idx, (orig, is_dir))| {
            let (stem, ext) = if !*is_dir && let Some((s, e)) = orig.rsplit_once('.') && !s.is_empty() {
                (s.to_string(), format!(".{e}"))
            } else {
                (orig.clone(), String::new())
            };

            let replaced = if find.is_empty() {
                stem
            } else {
                stem.replace(find, replace)
            };

            let num_str = match numbering {
                NumberingMode::None => String::new(),
                NumberingMode::OneDigit => format!("_{}", idx + 1),
                NumberingMode::TwoDigits => format!("_{:02}", idx + 1),
                NumberingMode::ThreeDigits => format!("_{:03}", idx + 1),
            };

            let mut new_stem = format!("{prefix}{replaced}{suffix}{num_str}");
            new_stem = match case_mode {
                CaseMode::Keep => new_stem,
                CaseMode::Lower => new_stem.to_lowercase(),
                CaseMode::Upper => new_stem.to_uppercase(),
                CaseMode::Title => to_title_case(&new_stem),
            };
            format!("{new_stem}{ext}")
        })
        .collect()
}

fn to_title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut cap_next = true;
    for ch in s.chars() {
        if !ch.is_alphanumeric() {
            cap_next = true;
            out.push(ch);
        } else if cap_next {
            for u in ch.to_uppercase() {
                out.push(u);
            }
            cap_next = false;
        } else {
            for l in ch.to_lowercase() {
                out.push(l);
            }
        }
    }
    out
}

pub fn show_bulk_rename_dialog(
    parent: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    items: Vec<EntryData>,
    on_done: Rc<dyn Fn()>,
) {
    if items.len() < 2 {
        return;
    }

    let dialog = adw::Dialog::builder()
        .title(&format!("Bulk Rename ({} items)", items.len()))
        .content_width(680)
        .content_height(560)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::builder().show_end_title_buttons(false).show_start_title_buttons(false).build();
    let btn_cancel = gtk::Button::builder().label("Cancel").build();
    let btn_apply = gtk::Button::builder().label(&format!("Rename {} Items", items.len())).build();
    btn_apply.add_css_class("suggested-action");
    header.pack_start(&btn_cancel);
    header.pack_end(&btn_apply);
    toolbar.add_top_bar(&header);

    let root_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_start(16)
        .margin_end(16)
        .margin_top(12)
        .margin_bottom(16)
        .build();

    let group = adw::PreferencesGroup::builder().title("Pattern").build();
    let find_row = adw::EntryRow::builder().title("Find Text").build();
    let replace_row = adw::EntryRow::builder().title("Replace With").build();
    let prefix_row = adw::EntryRow::builder().title("Add Prefix").build();
    let suffix_row = adw::EntryRow::builder().title("Add Suffix (before extension)").build();

    let num_list = gtk::StringList::new(&["None", "1, 2, 3…", "01, 02, 03…", "001, 002, 003…"]);
    let num_row = adw::ComboRow::builder().title("Numbering").model(&num_list).selected(0).build();

    let case_list = gtk::StringList::new(&["Keep Original", "lowercase", "UPPERCASE", "Title Case"]);
    let case_row = adw::ComboRow::builder().title("Letter Case").model(&case_list).selected(0).build();

    group.add(&find_row);
    group.add(&replace_row);
    group.add(&prefix_row);
    group.add(&suffix_row);
    group.add(&num_row);
    group.add(&case_row);
    root_box.append(&group);

    let warn_label = gtk::Label::builder()
        .xalign(0.0)
        .visible(false)
        .build();
    warn_label.add_css_class("bulk-error");
    root_box.append(&warn_label);

    let preview_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    preview_list.add_css_class("boxed-list");
    let preview_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&preview_list)
        .build();
    root_box.append(&preview_scroll);

    toolbar.set_content(Some(&root_box));
    dialog.set_child(Some(&toolbar));

    let originals: Rc<Vec<(String, bool)>> = Rc::new(items.iter().map(|e| (e.name.clone(), e.is_dir)).collect());
    let computed_names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    let refresh_preview = {
        let find_row = find_row.clone();
        let replace_row = replace_row.clone();
        let prefix_row = prefix_row.clone();
        let suffix_row = suffix_row.clone();
        let num_row = num_row.clone();
        let case_row = case_row.clone();
        let preview_list = preview_list.clone();
        let warn_label = warn_label.clone();
        let btn_apply = btn_apply.clone();
        let originals = originals.clone();
        let computed_names = computed_names.clone();

        Rc::new(move || {
            let numbering = match num_row.selected() {
                1 => NumberingMode::OneDigit,
                2 => NumberingMode::TwoDigits,
                3 => NumberingMode::ThreeDigits,
                _ => NumberingMode::None,
            };
            let case_mode = match case_row.selected() {
                1 => CaseMode::Lower,
                2 => CaseMode::Upper,
                3 => CaseMode::Title,
                _ => CaseMode::Keep,
            };
            let next_names = compute_bulk_names(
                &originals,
                &find_row.text(),
                &replace_row.text(),
                &prefix_row.text(),
                &suffix_row.text(),
                numbering,
                case_mode,
            );

            let mut seen = HashSet::new();
            let mut has_collision = false;
            let mut any_changed = false;
            for ((orig, _), next) in originals.iter().zip(next_names.iter()) {
                if next.is_empty() || next.contains('/') || !seen.insert(next.clone()) {
                    has_collision = true;
                }
                if orig != next {
                    any_changed = true;
                }
            }

            if has_collision {
                warn_label.set_text("Invalid or duplicate target filenames detected.");
                warn_label.set_visible(true);
            } else {
                warn_label.set_visible(false);
            }
            btn_apply.set_sensitive(!has_collision && any_changed);

            while let Some(child) = preview_list.first_child() {
                preview_list.remove(&child);
            }
            for ((orig, _), next) in originals.iter().zip(next_names.iter()).take(120) {
                let row = adw::ActionRow::builder()
                    .title(next)
                    .subtitle(orig)
                    .build();
                if orig != next {
                    row.add_css_class("bulk-changed");
                }
                preview_list.append(&row);
            }
            *computed_names.borrow_mut() = next_names;
        })
    };

    refresh_preview();

    for entry_row in [&find_row, &replace_row, &prefix_row, &suffix_row] {
        let cb = refresh_preview.clone();
        entry_row.connect_changed(move |_| cb());
    }
    let cb1 = refresh_preview.clone();
    num_row.connect_selected_notify(move |_| cb1());
    let cb2 = refresh_preview.clone();
    case_row.connect_selected_notify(move |_| cb2());

    let dlg_c = dialog.clone();
    btn_cancel.connect_clicked(move |_| {
        dlg_c.close();
    });

    let dlg_ok = dialog.clone();
    let toast_ref = toast_overlay.clone();
    let paths: Vec<PathBuf> = items.iter().map(|e| e.path.clone()).collect();
    btn_apply.connect_clicked(move |_| {
        let new_names = computed_names.borrow().clone();
        let pairs: Vec<(PathBuf, String)> = paths.iter().cloned().zip(new_names).collect();
        dlg_ok.close();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut renamed = 0usize;
            let mut first_err: Option<String> = None;
            // Two-pass staging when names swap within the same batch
            let pid = std::process::id();
            let mut staged: Vec<(PathBuf, String)> = Vec::new();
            for (i, (src, target_name)) in pairs.into_iter().enumerate() {
                let same_name = src.file_name().is_some_and(|n| n.to_string_lossy() == target_name);
                if same_name {
                    continue;
                }
                let tmp_name = format!(".rusfiles-tmp-{pid}-{i}-{}", src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let tmp_path = src.with_file_name(&tmp_name);
                match rf_linux::fileops::rename(&src, &tmp_name) {
                    Ok(_) => staged.push((tmp_path, target_name)),
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(format!("{e:#}"));
                        }
                    }
                }
            }
            for (tmp_path, target_name) in staged {
                match rf_linux::fileops::rename(&tmp_path, &target_name) {
                    Ok(_) => renamed += 1,
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(format!("{e:#}"));
                        }
                    }
                }
            }
            let _ = tx.send((renamed, first_err));
        });

        let toast_done = toast_ref.clone();
        let on_done_ref = on_done.clone();
        glib::timeout_add_local(Duration::from_millis(20), move || {
            if let Ok((count, err)) = rx.try_recv() {
                if let Some(e) = err {
                    toast_done.add_toast(adw::Toast::new(&format!("Renamed {count} item(s); error: {e}")));
                } else {
                    toast_done.add_toast(adw::Toast::new(&format!("Renamed {count} item(s)")));
                }
                on_done_ref();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    });

    dialog.present(Some(parent));
    find_row.grab_focus();
}

struct DiskChild {
    name: String,
    path: PathBuf,
    is_dir: bool,
    bytes: u64,
}

pub fn show_disk_usage_dialog(
    parent: &adw::ApplicationWindow,
    root_dir: PathBuf,
    on_navigate: Rc<dyn Fn(PathBuf)>,
) {
    let title = root_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root_dir.display().to_string());

    let dialog = adw::Dialog::builder()
        .title(&format!("Disk Usage — {title}"))
        .content_width(620)
        .content_height(540)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let subtitle = adw::WindowTitle::new("Disk Usage Analyzer", &root_dir.display().to_string());
    header.set_title_widget(Some(&subtitle));
    toolbar.add_top_bar(&header);

    let root_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_start(16)
        .margin_end(16)
        .margin_top(12)
        .margin_bottom(16)
        .build();

    let summary_label = gtk::Label::builder()
        .xalign(0.0)
        .label("Scanning folder sizes…")
        .build();
    summary_label.add_css_class("heading");
    root_box.append(&summary_label);

    let list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list_box.add_css_class("boxed-list");
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    root_box.append(&scroll);

    toolbar.set_content(Some(&root_box));
    dialog.set_child(Some(&toolbar));

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_dlg = cancel.clone();
    dialog.connect_closed(move |_| cancel_dlg.store(true, Ordering::Relaxed));

    let (tx, rx) = mpsc::channel::<Vec<DiskChild>>();
    let scan_dir = root_dir.clone();
    std::thread::spawn(move || {
        let Ok(rd) = std::fs::read_dir(&scan_dir) else {
            let _ = tx.send(Vec::new());
            return;
        };
        let mut results = Vec::new();
        for entry in rd.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let bytes = rf_linux::foldersize::folder_size(
                    &p,
                    &|| cancel.load(Ordering::Relaxed),
                    &mut |_| {},
                )
                .map(|fs| fs.bytes)
                .unwrap_or(0);
                results.push(DiskChild {
                    name,
                    path: p,
                    is_dir: true,
                    bytes,
                });
            } else {
                results.push(DiskChild {
                    name,
                    path: p,
                    is_dir: false,
                    bytes: meta.len(),
                });
            }
        }
        results.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        let _ = tx.send(results);
    });

    let list_ref = list_box.clone();
    let sum_ref = summary_label.clone();
    let dlg_ref = dialog.clone();
    glib::timeout_add_local(Duration::from_millis(25), move || {
        let Ok(entries) = rx.try_recv() else {
            return if list_ref.root().is_some() {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            };
        };

        let total: u64 = entries.iter().map(|e| e.bytes).sum();
        sum_ref.set_text(&format!("Total: {} across {} top-level items", format_size(total), entries.len()));

        for item in entries.into_iter().take(150) {
            let pct = if total > 0 { (item.bytes as f64 / total as f64).clamp(0.0, 1.0) } else { 0.0 };
            let ext = item.path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let icon = gtk::Image::from_icon_name(icon_for_entry(item.is_dir, &item.name, ext));
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(10)
                .margin_end(10)
                .build();
            let top = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(10).build();
            top.append(&icon);
            let name_lbl = gtk::Label::builder()
                .label(&item.name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let size_lbl = gtk::Label::builder()
                .label(&format!("{} ({:.1}%)", format_size(item.bytes), pct * 100.0))
                .build();
            size_lbl.add_css_class("numeric");
            size_lbl.add_css_class("dim-label");
            top.append(&name_lbl);
            top.append(&size_lbl);

            let bar = gtk::LevelBar::builder().min_value(0.0).max_value(1.0).value(pct).build();
            row_box.append(&top);
            row_box.append(&bar);

            let row = gtk::ListBoxRow::builder()
                .activatable(item.is_dir)
                .child(&row_box)
                .build();
            if item.is_dir {
                let p_nav = item.path.clone();
                let on_nav = on_navigate.clone();
                let d_close = dlg_ref.clone();
                row.connect_activate(move |_| {
                    on_nav(p_nav.clone());
                    d_close.close();
                });
            }
            list_ref.append(&row);
        }
        glib::ControlFlow::Break
    });

    dialog.present(Some(parent));
}

pub fn show_open_with_dialog(
    parent: &adw::ApplicationWindow,
    path: PathBuf,
    toast_overlay: &adw::ToastOverlay,
) {
    let dialog = adw::Dialog::builder()
        .title("Open With")
        .content_width(420)
        .content_height(520)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::builder()
        .show_end_title_buttons(false)
        .show_start_title_buttons(false)
        .build();
    toolbar.add_top_bar(&header);

    let root_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_start(14)
        .margin_end(14)
        .margin_top(8)
        .margin_bottom(14)
        .build();

    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let subtitle = gtk::Label::builder()
        .label(&format!("Choose an application for \"{filename}\""))
        .xalign(0.0)
        .wrap(true)
        .build();
    subtitle.add_css_class("dim-label");
    subtitle.add_css_class("caption");
    root_box.append(&subtitle);

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Filter applications…")
        .hexpand(true)
        .build();
    root_box.append(&search_entry);

    let list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list_box.add_css_class("boxed-list");
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&list_box)
        .build();
    root_box.append(&scroll);

    let mut apps: Vec<gio::AppInfo> = gio::AppInfo::all()
        .into_iter()
        .filter(|a| a.should_show())
        .collect();
    apps.sort_by_key(|a| a.display_name().to_lowercase());

    let dlg_close = dialog.clone();
    let toast_ref = toast_overlay.clone();
    let populate = Rc::new(move |filter: &str| {
        while let Some(child) = list_box.first_child() {
            list_box.remove(&child);
        }
        let needle = filter.trim().to_lowercase();
        for app in &apps {
            let name = app.display_name();
            if !needle.is_empty() && !name.to_lowercase().contains(&needle) {
                continue;
            }
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(10)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(8)
                .margin_end(8)
                .build();
            let icon = match app.icon() {
                Some(gicon) => gtk::Image::from_gicon(&gicon),
                None => gtk::Image::from_icon_name("application-x-executable"),
            };
            icon.set_pixel_size(28);
            row_box.append(&icon);
            let lbl = gtk::Label::builder()
                .label(name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            row_box.append(&lbl);
            let row = gtk::ListBoxRow::builder()
                .activatable(true)
                .selectable(false)
                .child(&row_box)
                .build();
            let app_launch = app.clone();
            let path_launch = path.clone();
            let dlg_l = dlg_close.clone();
            let toast_l = toast_ref.clone();
            row.connect_activate(move |_| {
                let file = gio::File::for_path(&path_launch);
                match app_launch.launch(&[file], None::<&gio::AppLaunchContext>) {
                    Ok(()) => {
                        dlg_l.close();
                    }
                    Err(e) => {
                        toast_l.add_toast(adw::Toast::new(&format!("Could not open: {e}")));
                    }
                }
            });
            list_box.append(&row);
        }
        if list_box.first_child().is_none() {
            let empty = gtk::Label::builder()
                .label("No matching applications")
                .margin_top(20)
                .margin_bottom(20)
                .build();
            empty.add_css_class("dim-label");
            list_box.append(&empty);
        }
    });

    populate("");
    let populate_ref = populate.clone();
    search_entry.connect_search_changed(move |se| {
        populate_ref(&se.text());
    });

    toolbar.set_content(Some(&root_box));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
    search_entry.grab_focus();
}

pub fn show_shortcuts_dialog(parent: &adw::ApplicationWindow) {
    let dialog = adw::PreferencesDialog::builder()
        .title("Keyboard Shortcuts")
        .build();
    let page = adw::PreferencesPage::new();

    let add_group = |title: &str, pairs: &[(&str, &str)]| {
        let g = adw::PreferencesGroup::builder().title(title).build();
        for (action, keys) in pairs {
            let row = adw::ActionRow::builder().title(*action).build();
            let badge = gtk::Label::builder().label(*keys).build();
            badge.add_css_class("type-pill");
            badge.add_css_class("numeric");
            row.add_suffix(&badge);
            g.add(&row);
        }
        page.add(&g);
    };

    add_group(
        "Navigation & Tabs",
        &[
            ("Back / Forward", "Alt+Left / Alt+Right"),
            ("Parent Folder", "Alt+Up"),
            ("Edit Location Bar", "Ctrl+L"),
            ("New Tab / Close Tab", "Ctrl+T / Ctrl+W"),
            ("Reopen Closed Tab", "Ctrl+Shift+T"),
            ("Toggle Split View", "F3"),
            ("Toggle Sidebar", "F9"),
            ("Bookmark Current Folder", "Ctrl+D"),
        ],
    );
    add_group(
        "Search, Preview & View",
        &[
            ("Parallel Recursive Search", "Ctrl+F"),
            ("Instant Quick Filter", "Ctrl+I"),
            ("Quick Look Preview", "Space"),
            ("Toggle Live Inspector", "F4"),
            ("List View / Grid View", "Ctrl+1 / Ctrl+2"),
            ("Zoom In / Out / Reset", "Ctrl++ / Ctrl+- / Ctrl+0"),
            ("Show Hidden Files", "Ctrl+H"),
            ("Preferences", "Ctrl+,"),
        ],
    );
    add_group(
        "File Operations",
        &[
            ("New Folder / New File", "Ctrl+Shift+N / Ctrl+Alt+N"),
            ("Rename / Bulk Rename", "F2 / Ctrl+M"),
            ("Duplicate Selected", "Ctrl+Shift+D"),
            ("Copy Path to Clipboard", "Ctrl+Shift+C"),
            ("Copy / Cut / Paste", "Ctrl+C / Ctrl+X / Ctrl+V"),
            ("Undo Last Action", "Ctrl+Z"),
            ("Move to Trash / Permanent Delete", "Delete / Shift+Delete"),
            ("Properties", "Alt+Return"),
        ],
    );

    dialog.add(&page);
    dialog.present(Some(parent));
}

pub fn show_about(parent: &adw::ApplicationWindow) {
    let about = adw::AboutDialog::builder()
        .application_name("RusFiles")
        .application_icon("io.github.thehamix.RusFiles")
        .version("2.2.0")
        .developer_name("TheHamiX")
        .license_type(gtk::License::Gpl30)
        .website("https://github.com/TheHamiX/TurboFiles")
        .issue_url("https://github.com/TheHamiX/TurboFiles/issues")
        .comments("Native GNOME / Fedora file manager redesigned in Rust with GTK4, Libadwaita, live inotify folder refresh, Preferences dialog, Open With picker, reopen closed tab, async thumbnails, Quick Look, Live Inspector, Bulk Rename, Archive creation, Disk Usage Analyzer, getdents64+statx listing, and FICLONE/copy_file_range transfers.")
        .build();
    about.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_rename_patterns_preserve_extension() {
        let items = vec![
            ("photo one.jpg".to_string(), false),
            ("photo two.jpg".to_string(), false),
            ("album one".to_string(), true),
        ];
        let out = compute_bulk_names(
            &items,
            "one",
            "1",
            "trip_",
            "_hq",
            NumberingMode::TwoDigits,
            CaseMode::Lower,
        );
        assert_eq!(out, vec!["trip_photo 1_hq_01.jpg", "trip_photo two_hq_02.jpg", "trip_album 1_hq_03"]);
    }
}
