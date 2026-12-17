// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::{Cell, RefCell};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use libadwaita as adw;
use adw::prelude::*;
use adw::{gdk, glib, gtk};
use rf_linux::foldersize::FolderSize;
use rf_linux::hash::Hashes;

use crate::model::{
    EntryData, format_date, format_size, is_previewable_image, is_previewable_text,
};
use crate::thumbs::ThumbCache;

enum PreviewMsg {
    Text { seq: u64, snippet: String },
    Archive { seq: u64, summary: String },
    FolderSize { seq: u64, size: FolderSize, done: bool },
}

enum HashMsg {
    Progress(u64, u64),
    Done(Result<Hashes, String>),
}

#[derive(Clone)]
pub struct InspectorPane {
    pub root: gtk::Box,
    preview_stack: gtk::Stack,
    preview_image: gtk::Image,
    preview_icon: gtk::Image,
    preview_code: gtk::Label,
    title_label: gtk::Label,
    subtitle_label: gtk::Label,
    meta_list: gtk::ListBox,
    size_value_label: Rc<RefCell<Option<gtk::Label>>>,
    hash_box: gtk::Box,
    hash_btn: gtk::Button,
    hash_progress: gtk::ProgressBar,
    hash_result_box: gtk::Box,
    sha256_label: gtk::Label,
    md5_label: gtk::Label,
    crc32_label: gtk::Label,
    thumbs: ThumbCache,
    toast_overlay: adw::ToastOverlay,
    gen_id: Rc<Cell<u64>>,
    cancel: Rc<RefCell<Arc<AtomicBool>>>,
    hash_cancel: Rc<RefCell<Arc<AtomicBool>>>,
    current_path: Rc<RefCell<Option<PathBuf>>>,
    last_sha256: Rc<RefCell<String>>,
}

impl InspectorPane {
    pub fn new(thumbs: ThumbCache, toast_overlay: adw::ToastOverlay) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(295)
            .visible(false)
            .build();
        root.add_css_class("inspector-pane");

        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_start(14)
            .margin_end(14)
            .margin_top(14)
            .margin_bottom(14)
            .build();

        // Preview card
        let preview_card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .halign(gtk::Align::Fill)
            .build();
        preview_card.add_css_class("inspector-preview-box");

        let preview_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .height_request(156)
            .build();

        let preview_icon = gtk::Image::builder()
            .pixel_size(72)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .icon_name("folder")
            .build();
        let preview_image = gtk::Image::builder()
            .pixel_size(148)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let code_scroll = gtk::ScrolledWindow::builder()
            .height_request(148)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        let preview_code = gtk::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .wrap(false)
            .selectable(true)
            .build();
        preview_code.add_css_class("code-preview");
        code_scroll.set_child(Some(&preview_code));

        preview_stack.add_named(&preview_icon, Some("icon"));
        preview_stack.add_named(&preview_image, Some("image"));
        preview_stack.add_named(&code_scroll, Some("code"));
        preview_stack.set_visible_child_name("icon");
        preview_card.append(&preview_stack);

        let title_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .label("Inspector")
            .build();
        title_label.add_css_class("title-4");

        let subtitle_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .label("Select a file or folder")
            .build();
        subtitle_label.add_css_class("dim-label");
        subtitle_label.add_css_class("caption");

        let meta_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        meta_list.add_css_class("boxed-list");

        // Hash computation section
        let hash_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .visible(false)
            .build();

        let hash_btn = gtk::Button::builder()
            .label("Compute SHA-256 & MD5")
            .icon_name("security-high-symbolic")
            .build();
        hash_btn.add_css_class("pill");

        let hash_progress = gtk::ProgressBar::builder().visible(false).build();
        let hash_result_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .visible(false)
            .build();

        let sha256_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::Char)
            .selectable(true)
            .build();
        sha256_label.add_css_class("hash-box");
        let md5_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::Char)
            .selectable(true)
            .build();
        md5_label.add_css_class("hash-box");
        let crc32_label = gtk::Label::builder()
            .xalign(0.0)
            .selectable(true)
            .build();
        crc32_label.add_css_class("hash-box");
        let copy_sha_btn = gtk::Button::builder()
            .label("Copy SHA-256")
            .icon_name("edit-copy-symbolic")
            .build();
        copy_sha_btn.add_css_class("flat");

        hash_result_box.append(&sha256_label);
        hash_result_box.append(&md5_label);
        hash_result_box.append(&crc32_label);
        hash_result_box.append(&copy_sha_btn);

        hash_box.append(&hash_btn);
        hash_box.append(&hash_progress);
        hash_box.append(&hash_result_box);

        content.append(&preview_card);
        content.append(&title_label);
        content.append(&subtitle_label);
        content.append(&meta_list);
        content.append(&hash_box);

        scroll.set_child(Some(&content));
        root.append(&scroll);

        let pane = Self {
            root,
            preview_stack,
            preview_image,
            preview_icon,
            preview_code,
            title_label,
            subtitle_label,
            meta_list,
            size_value_label: Rc::new(RefCell::new(None)),
            hash_box,
            hash_btn: hash_btn.clone(),
            hash_progress,
            hash_result_box,
            sha256_label,
            md5_label,
            crc32_label,
            thumbs,
            toast_overlay,
            gen_id: Rc::new(Cell::new(0)),
            cancel: Rc::new(RefCell::new(Arc::new(AtomicBool::new(false)))),
            hash_cancel: Rc::new(RefCell::new(Arc::new(AtomicBool::new(false)))),
            current_path: Rc::new(RefCell::new(None)),
            last_sha256: Rc::new(RefCell::new(String::new())),
        };

        let p_copy = pane.clone();
        copy_sha_btn.connect_clicked(move |_| {
            let sha = p_copy.last_sha256.borrow().clone();
            if !sha.is_empty()
                && let Some(disp) = gdk::Display::default()
            {
                disp.clipboard().set_text(&sha);
                p_copy.toast_overlay.add_toast(adw::Toast::new("Copied SHA-256 to clipboard"));
            }
        });

        let p_hash = pane.clone();
        hash_btn.connect_clicked(move |_| {
            p_hash.start_hash();
        });

        pane
    }

    pub fn set_visible_inspected(&self, show: bool) {
        self.root.set_visible(show);
        if !show {
            self.gen_id.set(self.gen_id.get().wrapping_add(1));
            self.cancel.borrow().store(true, Ordering::Relaxed);
            self.hash_cancel.borrow().store(true, Ordering::Relaxed);
        }
    }

    pub fn update_for_selection(&self, first: Option<EntryData>, sel_count: usize, sel_bytes: u64) {
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.hash_cancel.borrow().store(true, Ordering::Relaxed);
        let seq = self.gen_id.get().wrapping_add(1);
        self.gen_id.set(seq);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();

        while let Some(row) = self.meta_list.first_child() {
            self.meta_list.remove(&row);
        }
        *self.size_value_label.borrow_mut() = None;
        self.hash_result_box.set_visible(false);
        self.hash_progress.set_visible(false);
        self.hash_btn.set_sensitive(true);
        *self.last_sha256.borrow_mut() = String::new();

        if sel_count > 1 {
            *self.current_path.borrow_mut() = None;
            self.preview_icon.set_icon_name(Some("edit-select-all-symbolic"));
            self.preview_stack.set_visible_child_name("icon");
            self.title_label.set_text(&format!("{sel_count} items selected"));
            self.subtitle_label.set_text(&format!("Total file size: {}", format_size(sel_bytes)));
            self.add_meta_row("Selected Items", &sel_count.to_string());
            self.add_meta_row("Files Size", &format_size(sel_bytes));
            self.hash_box.set_visible(false);
            return;
        }

        let Some(entry) = first else {
            *self.current_path.borrow_mut() = None;
            self.preview_icon.set_icon_name(Some("folder"));
            self.preview_stack.set_visible_child_name("icon");
            self.title_label.set_text("No Selection");
            self.subtitle_label.set_text("Click an item to inspect");
            self.hash_box.set_visible(false);
            return;
        };

        *self.current_path.borrow_mut() = if entry.is_virtual() { None } else { Some(entry.path.clone()) };
        self.title_label.set_text(&entry.name);
        self.subtitle_label.set_text(&entry.type_text);

        self.add_meta_row("Type", &entry.type_text);
        if entry.is_dir {
            let lbl = self.add_meta_row("Size", "Calculating…");
            *self.size_value_label.borrow_mut() = Some(lbl);
        } else {
            self.add_meta_row("Size", &format!("{} ({} B)", entry.size_text, entry.size));
        }
        self.add_meta_row("Modified", &entry.date_text);

        if !entry.is_virtual()
            && let Ok(meta) = std::fs::symlink_metadata(&entry.path)
        {
            let mode = meta.mode() & 0o7777;
            self.add_meta_row("Mode", &format!("{mode:04o}"));
            if meta.file_type().is_symlink()
                && let Ok(target) = std::fs::read_link(&entry.path)
            {
                self.add_meta_row("Link Target", &target.display().to_string());
            }
        }

        let can_hash = !entry.is_dir && !entry.is_virtual();
        self.hash_box.set_visible(can_hash);

        if !self.root.is_visible() {
            return;
        }

        // Visual preview
        if !entry.is_dir && !entry.is_virtual() && is_previewable_image(&entry.path) {
            self.thumbs.bind_image(
                &self.preview_image,
                entry.path.clone(),
                entry.modified_ms,
                240,
                &entry.icon_name,
            );
            self.preview_stack.set_visible_child_name("image");
            return;
        }

        self.preview_icon.set_icon_name(Some(&entry.icon_name));
        self.preview_stack.set_visible_child_name("icon");

        if entry.is_virtual() {
            return;
        }

        let (tx, rx) = mpsc::channel::<PreviewMsg>();
        let path_bg = entry.path.clone();
        if entry.is_dir {
            std::thread::spawn(move || {
                let mut last_send = std::time::Instant::now();
                let res = rf_linux::foldersize::folder_size(
                    &path_bg,
                    &|| cancel.load(Ordering::Relaxed),
                    &mut |fs| {
                        if last_send.elapsed() >= Duration::from_millis(80) {
                            last_send = std::time::Instant::now();
                            let _ = tx.send(PreviewMsg::FolderSize {
                                seq,
                                size: *fs,
                                done: false,
                            });
                        }
                    },
                );
                if let Ok(fs) = res {
                    let _ = tx.send(PreviewMsg::FolderSize {
                        seq,
                        size: fs,
                        done: true,
                    });
                }
            });
        } else if is_previewable_text(&entry.path) {
            std::thread::spawn(move || {
                if let Some(snippet) = read_text_preview(&path_bg, 16 * 1024) {
                    let _ = tx.send(PreviewMsg::Text { seq, snippet });
                }
            });
        } else if rf_archive::is_supported(&entry.path) {
            std::thread::spawn(move || {
                if let Ok(items) = rf_archive::list(&path_bg) {
                    let total_bytes: u64 = items.iter().map(|i| i.size).sum();
                    let summary = format!(
                        "{} entries\n{} uncompressed",
                        items.len(),
                        format_size(total_bytes)
                    );
                    let _ = tx.send(PreviewMsg::Archive { seq, summary });
                }
            });
        } else {
            return;
        }

        let pane = self.clone();
        glib::timeout_add_local(Duration::from_millis(25), move || {
            if pane.gen_id.get() != seq {
                return glib::ControlFlow::Break;
            }
            let mut stop = false;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    PreviewMsg::Text { seq: g, snippet } if g == seq => {
                        pane.preview_code.set_text(&snippet);
                        pane.preview_stack.set_visible_child_name("code");
                        stop = true;
                    }
                    PreviewMsg::Archive { seq: g, summary } if g == seq => {
                        pane.add_meta_row("Archive", &summary);
                        stop = true;
                    }
                    PreviewMsg::FolderSize { seq: g, size, done } if g == seq => {
                        if let Some(lbl) = pane.size_value_label.borrow().as_ref() {
                            lbl.set_text(&format!(
                                "{} ({} files, {} dirs)",
                                format_size(size.bytes),
                                size.files,
                                size.dirs
                            ));
                        }
                        if done {
                            stop = true;
                        }
                    }
                    _ => {}
                }
            }
            if stop {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn start_hash(&self) {
        let Some(path) = self.current_path.borrow().clone() else {
            return;
        };
        self.hash_cancel.borrow().store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.hash_cancel.borrow_mut() = cancel.clone();

        self.hash_btn.set_sensitive(false);
        self.hash_progress.set_fraction(0.0);
        self.hash_progress.set_visible(true);
        self.hash_result_box.set_visible(false);

        let (tx, rx) = mpsc::channel::<HashMsg>();
        std::thread::spawn(move || {
            let res = rf_linux::hash::compute(
                &path,
                &mut |done, total| {
                    let _ = tx.send(HashMsg::Progress(done, total));
                },
                &|| cancel.load(Ordering::Relaxed),
            );
            let _ = tx.send(HashMsg::Done(res.map_err(|e| format!("{e:#}"))));
        });

        let pane = self.clone();
        let my_cancel = self.hash_cancel.borrow().clone();
        glib::timeout_add_local(Duration::from_millis(24), move || {
            if my_cancel.load(Ordering::Relaxed) {
                return glib::ControlFlow::Break;
            }
            let mut finished = None;
            let mut prog = None;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    HashMsg::Progress(d, t) => prog = Some((d, t)),
                    HashMsg::Done(res) => finished = Some(res),
                }
            }
            if let Some((done, total)) = prog {
                let frac = if total > 0 { (done as f64 / total as f64).clamp(0.0, 1.0) } else { 0.0 };
                pane.hash_progress.set_fraction(frac);
            }
            if let Some(res) = finished {
                pane.hash_progress.set_visible(false);
                pane.hash_btn.set_sensitive(true);
                match res {
                    Ok(h) => {
                        pane.sha256_label.set_text(&format!("SHA-256: {}", h.sha256));
                        pane.md5_label.set_text(&format!("MD5: {}", h.md5));
                        pane.crc32_label.set_text(&format!("CRC32: {}", h.crc32));
                        *pane.last_sha256.borrow_mut() = h.sha256;
                        pane.hash_result_box.set_visible(true);
                    }
                    Err(err) => {
                        pane.toast_overlay.add_toast(adw::Toast::new(&format!("Hash failed: {err}")));
                    }
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn add_meta_row(&self, title: &str, value: &str) -> gtk::Label {
        let row = adw::ActionRow::builder()
            .title(title)
            .build();
        let val_lbl = gtk::Label::builder()
            .label(value)
            .xalign(1.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .selectable(true)
            .max_width_chars(22)
            .build();
        val_lbl.add_css_class("dim-label");
        val_lbl.add_css_class("caption");
        row.add_suffix(&val_lbl);
        self.meta_list.append(&row);
        val_lbl
    }
}

pub fn show_quick_look(parent: &adw::ApplicationWindow, entry: &EntryData) {
    let dialog = adw::Dialog::builder()
        .title(&entry.name)
        .content_width(760)
        .content_height(560)
        .build();

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(&entry.name, &entry.type_text)));

    if !entry.is_virtual() {
        let open_btn = gtk::Button::builder()
            .label("Open Externally")
            .icon_name("external-link-symbolic")
            .build();
        let open_path = entry.path.clone();
        open_btn.connect_clicked(move |_| {
            let p = open_path.clone();
            std::thread::spawn(move || {
                let _ = rf_linux::shell::open(&p);
            });
        });
        header.pack_start(&open_btn);
    }
    toolbar.add_top_bar(&header);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_start(16)
        .margin_end(16)
        .margin_top(12)
        .margin_bottom(16)
        .hexpand(true)
        .vexpand(true)
        .build();

    if !entry.is_dir && !entry.is_virtual() && is_previewable_image(&entry.path) {
        let pic = gtk::Picture::for_file(&adw::gio::File::for_path(&entry.path));
        pic.set_keep_aspect_ratio(true);
        pic.set_hexpand(true);
        pic.set_vexpand(true);
        pic.set_can_shrink(true);
        body.append(&pic);
    } else if !entry.is_dir && !entry.is_virtual() && is_previewable_text(&entry.path) {
        let tv = gtk::TextView::builder()
            .editable(false)
            .monospace(true)
            .wrap_mode(gtk::WrapMode::WordChar)
            .hexpand(true)
            .vexpand(true)
            .build();
        tv.buffer().set_text("Loading text preview…");
        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&tv)
            .build();
        scroll.add_css_class("code-preview");
        body.append(&scroll);

        let (tx, rx) = mpsc::channel::<String>();
        let path_bg = entry.path.clone();
        std::thread::spawn(move || {
            let text = read_text_preview(&path_bg, 64 * 1024)
                .unwrap_or_else(|| "Binary or unreadable text file.".to_string());
            let _ = tx.send(text);
        });
        glib::timeout_add_local(Duration::from_millis(16), move || {
            if let Ok(text) = rx.try_recv() {
                tv.buffer().set_text(&text);
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    } else if !entry.is_dir && !entry.is_virtual() && rf_archive::is_supported(&entry.path) {
        let tv = gtk::TextView::builder()
            .editable(false)
            .monospace(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        tv.buffer().set_text("Reading archive table of contents…");
        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&tv)
            .build();
        body.append(&scroll);

        let (tx, rx) = mpsc::channel::<String>();
        let path_bg = entry.path.clone();
        std::thread::spawn(move || {
            let out = match rf_archive::list(&path_bg) {
                Ok(items) => {
                    let mut lines = Vec::with_capacity(items.len().min(202));
                    let total_size: u64 = items.iter().map(|i| i.size).sum();
                    lines.push(format!(
                        "{} entries · {} uncompressed\n{}",
                        items.len(),
                        format_size(total_size),
                        "-".repeat(56)
                    ));
                    for item in items.iter().take(200) {
                        if item.is_dir {
                            lines.push(format!("[DIR]  {}", item.path));
                        } else {
                            lines.push(format!("{:>9}  {}", format_size(item.size), item.path));
                        }
                    }
                    if items.len() > 200 {
                        lines.push(format!("… and {} more entries", items.len() - 200));
                    }
                    lines.join("\n")
                }
                Err(e) => format!("Failed to read archive: {e:#}"),
            };
            let _ = tx.send(out);
        });
        glib::timeout_add_local(Duration::from_millis(20), move || {
            if let Ok(text) = rx.try_recv() {
                tv.buffer().set_text(&text);
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    } else if entry.is_dir && !entry.is_virtual() {
        let status = adw::StatusPage::builder()
            .icon_name(&entry.icon_name)
            .title(&entry.name)
            .description("Calculating folder size…")
            .vexpand(true)
            .build();
        body.append(&status);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_dlg = cancel.clone();
        dialog.connect_closed(move |_| {
            cancel_dlg.store(true, Ordering::Relaxed);
        });
        let (tx, rx) = mpsc::channel::<FolderSize>();
        let path_bg = entry.path.clone();
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            if let Ok(fs) = rf_linux::foldersize::folder_size(
                &path_bg,
                &|| cancel.load(Ordering::Relaxed),
                &mut |partial| {
                    if last.elapsed() >= Duration::from_millis(90) {
                        last = std::time::Instant::now();
                        let _ = tx.send(*partial);
                    }
                },
            ) {
                let _ = tx.send(fs);
            }
        });
        let status_ref = status.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || {
            let mut latest = None;
            while let Ok(fs) = rx.try_recv() {
                latest = Some(fs);
            }
            if let Some(fs) = latest {
                status_ref.set_description(Some(&format!(
                    "{} ({} files, {} subfolders)",
                    format_size(fs.bytes),
                    fs.files,
                    fs.dirs
                )));
            }
            if status_ref.root().is_none() {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    } else {
        let status = adw::StatusPage::builder()
            .icon_name(&entry.icon_name)
            .title(&entry.name)
            .description(&format!("{} · {} · Modified {}", entry.type_text, entry.size_text, entry.date_text))
            .vexpand(true)
            .build();
        body.append(&status);
    }

    let footer = gtk::Label::builder()
        .label(&format!(
            "{} · {} · Modified {}",
            entry.type_text,
            entry.size_text,
            if entry.modified_ms > 0 { format_date(entry.modified_ms) } else { "—".to_string() }
        ))
        .xalign(0.0)
        .build();
    footer.add_css_class("dim-label");
    footer.add_css_class("caption");
    body.append(&footer);

    // Press Space again inside Quick Look to close it immediately
    let key_ctrl = gtk::EventControllerKey::new();
    let dlg_close = dialog.clone();
    key_ctrl.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::space || key == gdk::Key::Escape {
            dlg_close.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    dialog.add_controller(key_ctrl);

    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

fn read_text_preview(path: &std::path::Path, max_bytes: usize) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(8192));
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    if buf.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}
