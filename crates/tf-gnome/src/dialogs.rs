// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::Cell;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use adw::prelude::*;
use adw::gtk;

use crate::model::{format_date, format_size};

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
    };

    add_kv(&general, "Name", &name);
    add_kv(&general, "Type", kind);
    add_kv(&general, "Location", &location);
    if !meta.is_dir() {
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

pub fn show_about(parent: &adw::ApplicationWindow) {
    let about = adw::AboutDialog::builder()
        .application_name("RusFiles")
        .application_icon("system-file-manager")
        .version("1.0.0")
        .developer_name("TheHamiX")
        .license_type(gtk::License::Gpl30)
        .website("https://github.com/TheHamiX/TurboFiles")
        .issue_url("https://github.com/TheHamiX/TurboFiles/issues")
        .comments("Native GNOME / Fedora file manager redesigned in Rust with GTK4, Libadwaita, getdents64+statx listing, FICLONE/copy_file_range transfers, and parallel search.")
        .build();
    about.present(Some(parent));
}
