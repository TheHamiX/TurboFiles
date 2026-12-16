// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use libadwaita as adw;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};
use rf_linux::fileops::Transfer;

use crate::dialogs;
use crate::model::{EntryData, FileItem, SortKey, format_size, sort_entries};
use crate::ops::{self, ClipboardState, ListMsg, Location, OpMsg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    List,
    Grid,
}

pub struct PaneCallbacks {
    pub on_location_changed: Box<dyn Fn(&Location)>,
    pub on_open_new_tab: Box<dyn Fn(Location)>,
    pub on_focus: Box<dyn Fn()>,
}

struct Inner {
    location: Location,
    history: Vec<Location>,
    history_idx: usize,
    entries: Vec<EntryData>,
    sort_key: SortKey,
    sort_desc: bool,
    show_hidden: bool,
    view_mode: ViewMode,
    gen_id: u64,
    cancel: Arc<AtomicBool>,
    last_elapsed_ms: Option<f64>,
}

#[derive(Clone)]
pub struct FilePane {
    pub root: gtk::Box,
    inner: Rc<RefCell<Inner>>,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    view_stack: gtk::Stack,
    column_view: gtk::ColumnView,
    grid_view: gtk::GridView,
    breadcrumb_box: gtk::Box,
    path_entry: gtk::Entry,
    path_stack: gtk::Stack,
    pub search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    banner: adw::Banner,
    status_label: gtk::Label,
    progress_bar: gtk::ProgressBar,
    empty_status: adw::StatusPage,
    clipboard: ClipboardState,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    callbacks: Rc<PaneCallbacks>,
    suppress_search: Rc<Cell<bool>>,
}

impl FilePane {
    pub fn new(
        initial: Location,
        clipboard: ClipboardState,
        window: adw::ApplicationWindow,
        toast_overlay: adw::ToastOverlay,
        callbacks: PaneCallbacks,
    ) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();

        // Top location bar (Breadcrumbs <-> Path Entry)
        let path_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .hexpand(true)
            .build();

        let crumbs_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .build();
        let breadcrumb_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .valign(gtk::Align::Center)
            .build();
        breadcrumb_box.add_css_class("linked");
        crumbs_scroll.set_child(Some(&breadcrumb_box));

        let crumbs_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        crumbs_row.append(&crumbs_scroll);
        let edit_path_btn = gtk::Button::builder()
            .icon_name("document-edit-symbolic")
            .tooltip_text("Edit path (Ctrl+L)")
            .build();
        edit_path_btn.add_css_class("flat");
        crumbs_row.append(&edit_path_btn);
        path_stack.add_named(&crumbs_row, Some("crumbs"));

        let entry_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .margin_start(8)
            .margin_end(8)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        let path_entry = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text("Enter path (e.g. /home/user, ~, trash:///)")
            .build();
        let cancel_path_btn = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Cancel (Esc)")
            .build();
        cancel_path_btn.add_css_class("flat");
        entry_row.append(&path_entry);
        entry_row.append(&cancel_path_btn);
        path_stack.add_named(&entry_row, Some("entry"));
        path_stack.set_visible_child_name("crumbs");

        let top_sep = gtk::Separator::new(gtk::Orientation::Horizontal);

        // Search bar
        let search_entry = gtk::SearchEntry::builder()
            .hexpand(true)
            .placeholder_text("Parallel Turbo Search in current folder…")
            .build();
        let search_bar = gtk::SearchBar::builder()
            .child(&search_entry)
            .show_close_button(true)
            .build();
        search_bar.connect_entry(&search_entry);

        // Context banner (Trash / Archive actions)
        let banner = adw::Banner::builder().revealed(false).build();

        // Model & Virtualized Views
        let store = gio::ListStore::new::<FileItem>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));

        let column_view = build_column_view(&selection);
        let list_scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&column_view)
            .build();

        let grid_view = build_grid_view(&selection);
        let grid_scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&grid_view)
            .build();

        let empty_status = adw::StatusPage::builder()
            .icon_name("folder-symbolic")
            .title("Folder is Empty")
            .build();

        let view_stack = gtk::Stack::builder()
            .hexpand(true)
            .vexpand(true)
            .build();
        view_stack.add_named(&list_scroll, Some("list"));
        view_stack.add_named(&grid_scroll, Some("grid"));
        view_stack.add_named(&empty_status, Some("empty"));
        view_stack.set_visible_child_name("list");

        // Status Bar
        let status_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_start(12)
            .margin_end(12)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        let status_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .label("Loading…")
            .build();
        status_label.add_css_class("dim-label");
        status_label.add_css_class("caption");
        let progress_bar = gtk::ProgressBar::builder()
            .visible(false)
            .valign(gtk::Align::Center)
            .width_request(180)
            .build();
        status_bar.append(&status_label);
        status_bar.append(&progress_bar);

        root.append(&path_stack);
        root.append(&top_sep);
        root.append(&search_bar);
        root.append(&banner);
        root.append(&view_stack);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&status_bar);

        let inner = Rc::new(RefCell::new(Inner {
            location: initial.clone(),
            history: vec![initial.clone()],
            history_idx: 0,
            entries: Vec::new(),
            sort_key: SortKey::Name,
            sort_desc: false,
            show_hidden: false,
            view_mode: ViewMode::List,
            gen_id: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            last_elapsed_ms: None,
        }));

        let pane = Self {
            root,
            inner,
            store,
            selection,
            view_stack,
            column_view,
            grid_view,
            breadcrumb_box,
            path_entry,
            path_stack,
            search_bar,
            search_entry,
            banner,
            status_label,
            progress_bar,
            empty_status,
            clipboard,
            window,
            toast_overlay,
            callbacks: Rc::new(callbacks),
            suppress_search: Rc::new(Cell::new(false)),
        };

        pane.wire_events(edit_path_btn, cancel_path_btn);
        pane.navigate_internal(initial, false);
        pane
    }

    fn wire_events(&self, edit_path_btn: gtk::Button, cancel_path_btn: gtk::Button) {
        // Focus tracking for dual-pane support
        let click_focus = gtk::GestureClick::builder().button(0).build();
        click_focus.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pane_focus = self.clone();
        click_focus.connect_pressed(move |_, _, _, _| {
            (pane_focus.callbacks.on_focus)();
        });
        self.root.add_controller(click_focus);

        // Path entry editing
        let pane_edit = self.clone();
        edit_path_btn.connect_clicked(move |_| pane_edit.focus_path_entry());
        let pane_cancel = self.clone();
        cancel_path_btn.connect_clicked(move |_| {
            pane_cancel.path_stack.set_visible_child_name("crumbs");
        });
        let pane_act = self.clone();
        self.path_entry.connect_activate(move |entry| {
            let raw = entry.text().trim().to_string();
            pane_act.path_stack.set_visible_child_name("crumbs");
            if raw.is_empty() {
                return;
            }
            if raw.eq_ignore_ascii_case("trash://") || raw.eq_ignore_ascii_case("trash:///") {
                pane_act.navigate(Location::Trash);
                return;
            }
            let expanded = if raw == "~" {
                dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
            } else if let Some(rest) = raw.strip_prefix("~/") {
                dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")).join(rest)
            } else {
                PathBuf::from(&raw)
            };
            if expanded.is_dir() {
                pane_act.navigate(Location::Dir(expanded));
            } else if expanded.is_file() && rf_archive::is_supported(&expanded) {
                pane_act.navigate(Location::Archive { file: expanded, inner: String::new() });
            } else {
                pane_act.toast_overlay.add_toast(adw::Toast::new(&format!("Folder not found: {}", expanded.display())));
            }
        });
        let entry_key = gtk::EventControllerKey::new();
        let pane_esc = self.clone();
        entry_key.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                pane_esc.path_stack.set_visible_child_name("crumbs");
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.path_entry.add_controller(entry_key);

        // Live parallel search
        let pane_search = self.clone();
        self.search_entry.connect_search_changed(move |se| {
            if pane_search.suppress_search.get() {
                return;
            }
            let query = se.text().trim().to_string();
            let root_opt = {
                let st = pane_search.inner.borrow();
                st.location.dir_path().map(Path::to_path_buf)
            };
            let Some(root_dir) = root_opt else { return };
            if query.is_empty() {
                pane_search.navigate_internal(Location::Dir(root_dir), false);
            } else {
                pane_search.navigate_internal(Location::Search { root: root_dir, query }, false);
            }
        });

        // Activation (double-click / Enter) on List and Grid views
        let pane_col = self.clone();
        self.column_view.connect_activate(move |_, pos| {
            pane_col.activate_at(pos);
        });
        let pane_grid = self.clone();
        self.grid_view.connect_activate(move |_, pos| {
            pane_grid.activate_at(pos);
        });

        // Selection status update
        let pane_sel = self.clone();
        self.selection.connect_selection_changed(move |_, _, _| {
            pane_sel.update_status_label();
        });

        // Banner click action (Empty Trash or Extract Archive)
        let pane_ban = self.clone();
        self.banner.connect_button_clicked(move |_| {
            let loc = pane_ban.inner.borrow().location.clone();
            match loc {
                Location::Trash => pane_ban.prompt_empty_trash(),
                Location::Archive { file, .. } => pane_ban.extract_archive_here(file),
                _ => {}
            }
        });

        // Context Menu (Right click) + SimpleActionGroup
        self.setup_context_menu();
    }

    fn setup_context_menu(&self) {
        let group = gio::SimpleActionGroup::new();

        let add_act = |name: &str, f: Box<dyn Fn()>| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| f());
            group.add_action(&action);
        };

        let p = self.clone();
        add_act("open", Box::new(move || p.open_first_selected()));
        let p = self.clone();
        add_act("new_tab", Box::new(move || {
            if let Some(item) = p.selected_entries().into_iter().next() {
                if item.is_dir && item.archive_inner.is_none() && item.trash_key.is_none() {
                    (p.callbacks.on_open_new_tab)(Location::Dir(item.path));
                }
            }
        }));
        let p = self.clone();
        add_act("extract", Box::new(move || {
            if let Some(item) = p.selected_entries().into_iter().next()
                && !item.is_dir
                && rf_archive::is_supported(&item.path)
            {
                p.extract_archive_here(item.path);
            }
        }));
        let p = self.clone();
        add_act("cut", Box::new(move || p.cut_selected()));
        let p = self.clone();
        add_act("copy", Box::new(move || p.copy_selected()));
        let p = self.clone();
        add_act("paste", Box::new(move || p.paste_here()));
        let p = self.clone();
        add_act("rename", Box::new(move || p.prompt_rename()));
        let p = self.clone();
        add_act("new_folder", Box::new(move || p.prompt_new_folder()));
        let p = self.clone();
        add_act("symlink", Box::new(move || p.create_symlinks()));
        let p = self.clone();
        add_act("terminal", Box::new(move || p.open_terminal()));
        let p = self.clone();
        add_act("trash", Box::new(move || p.delete_selected(false)));
        let p = self.clone();
        add_act("delete", Box::new(move || p.delete_selected(true)));
        let p = self.clone();
        add_act("restore", Box::new(move || p.restore_selected_trash()));
        let p = self.clone();
        add_act("properties", Box::new(move || p.open_properties()));

        self.root.insert_action_group("pane", Some(&group));

        let build_menu_popover: Rc<dyn Fn(&FilePane, f64, f64, &gtk::Widget)> = Rc::new(move |pane: &FilePane, x: f64, y: f64, target_widget: &gtk::Widget| {
            let loc = pane.inner.borrow().location.clone();
            let sel = pane.selected_entries();
            let has_sel = !sel.is_empty();
            let single = sel.len() == 1;
            let in_trash = matches!(loc, Location::Trash);
            let in_dir = matches!(loc, Location::Dir(_));
            let single_dir = single && sel[0].is_dir && sel[0].trash_key.is_none() && sel[0].archive_inner.is_none();
            let single_archive = single && !sel[0].is_dir && rf_archive::is_supported(&sel[0].path);
            let can_paste = in_dir && pane.clipboard.borrow().is_some();

            let set_en = |name: &str, en: bool| {
                if let Some(a) = group.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
                    a.set_enabled(en);
                }
            };
            set_en("open", single && !in_trash);
            set_en("new_tab", single_dir);
            set_en("extract", single_archive && in_dir);
            set_en("cut", has_sel && in_dir);
            set_en("copy", has_sel && !in_trash && !matches!(loc, Location::Archive { .. }));
            set_en("paste", can_paste);
            set_en("rename", single && in_dir);
            set_en("new_folder", in_dir);
            set_en("symlink", has_sel && in_dir);
            set_en("terminal", in_dir || single_dir);
            set_en("trash", has_sel && !in_trash && !matches!(loc, Location::Archive { .. }));
            set_en("delete", has_sel && !matches!(loc, Location::Archive { .. }));
            set_en("restore", has_sel && in_trash);
            set_en("properties", single && !in_trash && !matches!(loc, Location::Archive { .. }));

            let menu = gio::Menu::new();
            if in_trash {
                let s1 = gio::Menu::new();
                s1.append(Some("Restore from Trash"), Some("pane.restore"));
                s1.append(Some("Delete Permanently"), Some("pane.delete"));
                menu.append_section(None, &s1);
            } else {
                if single {
                    let s1 = gio::Menu::new();
                    s1.append(Some("Open"), Some("pane.open"));
                    if single_dir {
                        s1.append(Some("Open in New Tab"), Some("pane.new_tab"));
                    }
                    if single_archive && in_dir {
                        s1.append(Some("Extract Here"), Some("pane.extract"));
                    }
                    menu.append_section(None, &s1);
                }

                let s2 = gio::Menu::new();
                if has_sel {
                    s2.append(Some("Cut"), Some("pane.cut"));
                    s2.append(Some("Copy"), Some("pane.copy"));
                }
                if in_dir {
                    s2.append(Some("Paste"), Some("pane.paste"));
                }
                if s2.n_items() > 0 {
                    menu.append_section(None, &s2);
                }

                if in_dir {
                    let s3 = gio::Menu::new();
                    s3.append(Some("New Folder…"), Some("pane.new_folder"));
                    if single {
                        s3.append(Some("Rename…"), Some("pane.rename"));
                    }
                    if has_sel {
                        s3.append(Some("Create Symbolic Link"), Some("pane.symlink"));
                    }
                    s3.append(Some("Open in Terminal"), Some("pane.terminal"));
                    menu.append_section(None, &s3);
                }

                if has_sel && !matches!(loc, Location::Archive { .. }) {
                    let s4 = gio::Menu::new();
                    s4.append(Some("Move to Trash"), Some("pane.trash"));
                    s4.append(Some("Delete Permanently"), Some("pane.delete"));
                    menu.append_section(None, &s4);
                }
                if single && !matches!(loc, Location::Archive { .. }) {
                    let s5 = gio::Menu::new();
                    s5.append(Some("Properties"), Some("pane.properties"));
                    menu.append_section(None, &s5);
                }
            }

            let popover = gtk::PopoverMenu::from_model(Some(&menu));
            popover.set_parent(target_widget);
            popover.set_has_arrow(false);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            popover.connect_closed(|p| {
                p.unparent();
            });
            popover.popup();
        });

        for view_widget in [self.column_view.clone().upcast::<gtk::Widget>(), self.grid_view.clone().upcast::<gtk::Widget>()] {
            let gesture = gtk::GestureClick::builder().button(3).build();
            let pane_ref = self.clone();
            let widget_ref = view_widget.clone();
            let builder = build_menu_popover.clone();
            gesture.connect_pressed(move |_, _, x, y| {
                (pane_ref.callbacks.on_focus)();
                builder(&pane_ref, x, y, &widget_ref);
            });
            view_widget.add_controller(gesture);
        }
    }

    pub fn location(&self) -> Location {
        self.inner.borrow().location.clone()
    }

    pub fn can_go_back(&self) -> bool {
        self.inner.borrow().history_idx > 0
    }

    pub fn can_go_forward(&self) -> bool {
        let st = self.inner.borrow();
        st.history_idx + 1 < st.history.len()
    }

    pub fn navigate(&self, loc: Location) {
        let push = {
            let st = self.inner.borrow();
            st.location != loc
        };
        if !matches!(loc, Location::Search { .. }) {
            self.suppress_search.set(true);
            if !self.search_entry.text().is_empty() {
                self.search_entry.set_text("");
            }
            self.search_bar.set_search_mode(false);
            self.suppress_search.set(false);
        }
        self.navigate_internal(loc, push);
    }

    fn navigate_internal(&self, loc: Location, push_history: bool) {
        let (gen_id, cancel, show_hidden) = {
            let mut st = self.inner.borrow_mut();
            st.cancel.store(true, Ordering::Relaxed);
            st.gen_id += 1;
            let cancel = Arc::new(AtomicBool::new(false));
            st.cancel = cancel.clone();
            st.last_elapsed_ms = None;
            st.entries.clear();

            if push_history {
                let idx = st.history_idx;
                st.history.truncate(idx + 1);
                st.history.push(loc.clone());
                st.history_idx = st.history.len() - 1;
            }
            st.location = loc.clone();
            (st.gen_id, cancel, st.show_hidden)
        };

        self.store.remove_all();
        self.update_breadcrumbs(&loc);
        self.update_banner(&loc);
        self.path_entry.set_text(&loc.address_text());
        self.status_label.set_text("Loading…");
        self.apply_visible_view();
        (self.callbacks.on_location_changed)(&loc);

        let (tx, rx) = mpsc::channel();
        ops::spawn_load_location(loc, gen_id, show_hidden, cancel, tx);

        let pane = self.clone();
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let cur_gen = pane.inner.borrow().gen_id;
            if cur_gen != gen_id {
                return glib::ControlFlow::Break;
            }
            let mut new_items = Vec::new();
            let mut finished = None;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    ListMsg::Batch { gen_id: g, items } if g == gen_id => new_items.extend(items),
                    ListMsg::Done { gen_id: g, elapsed_ms, error } if g == gen_id => {
                        finished = Some((elapsed_ms, error));
                    }
                    _ => {}
                }
            }

            if !new_items.is_empty() {
                let objects: Vec<FileItem> = new_items.iter().cloned().map(FileItem::new).collect();
                pane.inner.borrow_mut().entries.extend(new_items);
                pane.store.extend_from_slice(&objects);
                pane.apply_visible_view();
                pane.update_status_label();
            }

            if let Some((elapsed_ms, error)) = finished {
                {
                    let mut st = pane.inner.borrow_mut();
                    st.last_elapsed_ms = Some(elapsed_ms);
                    let key = st.sort_key;
                    let desc = st.sort_desc;
                    sort_entries(&mut st.entries, key, desc);
                }
                pane.rebuild_store_from_entries();
                pane.apply_visible_view();
                pane.update_status_label();
                if let Some(err) = error {
                    pane.toast_overlay.add_toast(adw::Toast::new(&format!("Could not read folder: {err}")));
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn rebuild_store_from_entries(&self) {
        let objects: Vec<FileItem> = {
            let st = self.inner.borrow();
            st.entries.iter().cloned().map(FileItem::new).collect()
        };
        self.store.splice(0, self.store.n_items(), &objects);
    }

    fn apply_visible_view(&self) {
        if self.store.n_items() == 0 && self.inner.borrow().last_elapsed_ms.is_some() {
            let loc = self.inner.borrow().location.clone();
            match loc {
                Location::Trash => {
                    self.empty_status.set_icon_name(Some("user-trash-symbolic"));
                    self.empty_status.set_title("Trash is Empty");
                }
                Location::Search { .. } => {
                    self.empty_status.set_icon_name(Some("system-search-symbolic"));
                    self.empty_status.set_title("No Results Found");
                }
                _ => {
                    self.empty_status.set_icon_name(Some("folder-symbolic"));
                    self.empty_status.set_title("Folder is Empty");
                }
            }
            self.view_stack.set_visible_child_name("empty");
            return;
        }
        let target = match self.inner.borrow().view_mode {
            ViewMode::List => "list",
            ViewMode::Grid => "grid",
        };
        self.view_stack.set_visible_child_name(target);
    }

    fn update_breadcrumbs(&self, loc: &Location) {
        while let Some(child) = self.breadcrumb_box.first_child() {
            self.breadcrumb_box.remove(&child);
        }
        match loc {
            Location::Dir(path) => {
                let mut crumbs: Vec<(String, PathBuf)> = Vec::new();
                let mut cur = Some(path.as_path());
                while let Some(p) = cur {
                    let label = if p == Path::new("/") {
                        "/".to_string()
                    } else {
                        p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
                    };
                    crumbs.push((label, p.to_path_buf()));
                    cur = p.parent();
                }
                crumbs.reverse();
                let total = crumbs.len();
                for (i, (label, target)) in crumbs.into_iter().enumerate() {
                    let btn = gtk::Button::builder().label(&label).build();
                    if i + 1 == total {
                        btn.add_css_class("flat");
                        btn.add_css_class("heading");
                    } else {
                        btn.add_css_class("flat");
                    }
                    let pane = self.clone();
                    btn.connect_clicked(move |_| {
                        pane.navigate(Location::Dir(target.clone()));
                    });
                    self.breadcrumb_box.append(&btn);
                }
            }
            Location::Trash => {
                let lbl = gtk::Label::builder().label("Trash").margin_start(6).build();
                lbl.add_css_class("heading");
                self.breadcrumb_box.append(&lbl);
            }
            Location::Archive { file, inner } => {
                let parent_btn = gtk::Button::builder()
                    .label(file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into()))
                    .build();
                parent_btn.add_css_class("flat");
                let pane = self.clone();
                let f = file.clone();
                parent_btn.connect_clicked(move |_| {
                    pane.navigate(Location::Archive { file: f.clone(), inner: String::new() });
                });
                self.breadcrumb_box.append(&parent_btn);
                if !inner.is_empty() {
                    let mut acc = String::new();
                    for part in inner.split('/').filter(|s| !s.is_empty()) {
                        if !acc.is_empty() {
                            acc.push('/');
                        }
                        acc.push_str(part);
                        let part_btn = gtk::Button::builder().label(part).build();
                        part_btn.add_css_class("flat");
                        let pane = self.clone();
                        let f = file.clone();
                        let sub = acc.clone();
                        part_btn.connect_clicked(move |_| {
                            pane.navigate(Location::Archive { file: f.clone(), inner: sub.clone() });
                        });
                        self.breadcrumb_box.append(&part_btn);
                    }
                }
            }
            Location::Search { root, query } => {
                let lbl = gtk::Label::builder()
                    .label(&format!("Search \"{}\" in {}", query, root.display()))
                    .margin_start(6)
                    .build();
                lbl.add_css_class("heading");
                self.breadcrumb_box.append(&lbl);
            }
        }
    }

    fn update_banner(&self, loc: &Location) {
        match loc {
            Location::Trash => {
                self.banner.set_title("Items in Trash can be restored or permanently removed");
                self.banner.set_button_label(Some("Empty Trash"));
                self.banner.set_revealed(true);
            }
            Location::Archive { file, .. } => {
                let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Archive".into());
                self.banner.set_title(&format!("Browsing archive: {name}"));
                self.banner.set_button_label(Some("Extract Here"));
                self.banner.set_revealed(true);
            }
            _ => self.banner.set_revealed(false),
        }
    }

    fn update_status_label(&self) {
        let total = self.store.n_items();
        let sel = self.selected_entries();
        let elapsed = self.inner.borrow().last_elapsed_ms;
        let timing = match elapsed {
            Some(ms) if ms < 10.0 => format!(" · {ms:.1} ms"),
            Some(ms) => format!(" · {ms:.0} ms"),
            None => " · scanning…".to_string(),
        };
        if sel.is_empty() {
            self.status_label.set_text(&format!("{total} items{timing}"));
        } else {
            let bytes: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            let size_part = if bytes > 0 { format!(" ({})", format_size(bytes)) } else { String::new() };
            self.status_label.set_text(&format!("{} selected{size_part} · {total} items{timing}", sel.len()));
        }
    }

    pub fn go_back(&self) {
        let target = {
            let mut st = self.inner.borrow_mut();
            if st.history_idx == 0 {
                return;
            }
            st.history_idx -= 1;
            st.history[st.history_idx].clone()
        };
        self.navigate_internal(target, false);
    }

    pub fn go_forward(&self) {
        let target = {
            let mut st = self.inner.borrow_mut();
            if st.history_idx + 1 >= st.history.len() {
                return;
            }
            st.history_idx += 1;
            st.history[st.history_idx].clone()
        };
        self.navigate_internal(target, false);
    }

    pub fn go_up(&self) {
        let loc = self.inner.borrow().location.clone();
        match loc {
            Location::Dir(p) => {
                if let Some(parent) = p.parent() {
                    self.navigate(Location::Dir(parent.to_path_buf()));
                }
            }
            Location::Archive { file, inner } => {
                if inner.is_empty() {
                    if let Some(parent) = file.parent() {
                        self.navigate(Location::Dir(parent.to_path_buf()));
                    }
                } else {
                    let next_inner = inner.rsplit_once('/').map(|(head, _)| head.to_string()).unwrap_or_default();
                    self.navigate(Location::Archive { file, inner: next_inner });
                }
            }
            Location::Search { root, .. } => self.navigate(Location::Dir(root)),
            Location::Trash => {}
        }
    }

    pub fn refresh(&self) {
        let loc = self.inner.borrow().location.clone();
        self.navigate_internal(loc, false);
    }

    pub fn toggle_hidden(&self) {
        let next = {
            let mut st = self.inner.borrow_mut();
            st.show_hidden = !st.show_hidden;
            st.show_hidden
        };
        let msg = if next { "Showing hidden files" } else { "Hiding hidden files" };
        self.toast_overlay.add_toast(adw::Toast::new(msg));
        self.refresh();
    }

    pub fn set_view_mode(&self, mode: ViewMode) {
        self.inner.borrow_mut().view_mode = mode;
        self.apply_visible_view();
    }

    pub fn set_sort(&self, key: SortKey, desc: bool) {
        {
            let mut st = self.inner.borrow_mut();
            st.sort_key = key;
            st.sort_desc = desc;
            sort_entries(&mut st.entries, key, desc);
        }
        self.rebuild_store_from_entries();
    }

    pub fn focus_path_entry(&self) {
        let text = self.inner.borrow().location.address_text();
        self.path_entry.set_text(&text);
        self.path_stack.set_visible_child_name("entry");
        self.path_entry.grab_focus();
        self.path_entry.select_region(0, -1);
    }

    pub fn toggle_search(&self) {
        let active = !self.search_bar.is_search_mode();
        self.search_bar.set_search_mode(active);
        if active {
            self.search_entry.grab_focus();
        }
    }

    pub fn selected_entries(&self) -> Vec<EntryData> {
        let bs = self.selection.selection();
        let n = bs.size() as usize;
        if n == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(n.min(1024));
        if let Some((mut iter, mut pos)) = gtk::BitsetIter::init_first(&bs) {
            loop {
                if let Some(item) = self.store.item(pos).and_then(|o| o.downcast::<FileItem>().ok()) {
                    out.push(item.data().clone());
                }
                if let Some(next) = iter.next() {
                    pos = next;
                } else {
                    break;
                }
            }
        }
        out
    }

    fn activate_at(&self, pos: u32) {
        let Some(item) = self.store.item(pos).and_then(|o| o.downcast::<FileItem>().ok()) else {
            return;
        };
        let data = item.data().clone();
        if data.trash_key.is_some() {
            return;
        }
        if let Some(inner) = data.archive_inner {
            if data.is_dir {
                self.navigate(Location::Archive { file: data.path, inner });
            }
            return;
        }
        if data.is_dir {
            self.navigate(Location::Dir(data.path));
        } else if rf_archive::is_supported(&data.path) {
            self.navigate(Location::Archive { file: data.path, inner: String::new() });
        } else {
            let p = data.path;
            std::thread::spawn(move || {
                if let Err(e) = rf_linux::shell::open(&p) {
                    eprintln!("open {}: {e:#}", p.display());
                }
            });
        }
    }

    fn open_first_selected(&self) {
        let bs = self.selection.selection();
        if let Some((_, first)) = gtk::BitsetIter::init_first(&bs) {
            self.activate_at(first);
        }
    }

    pub fn copy_selected(&self) {
        let items: Vec<PathBuf> = self.selected_entries().into_iter().filter(|e| e.trash_key.is_none() && e.archive_inner.is_none()).map(|e| e.path).collect();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        *self.clipboard.borrow_mut() = Some((Transfer::Copy, items));
        self.toast_overlay.add_toast(adw::Toast::new(&format!("Copied {n} item(s)")));
    }

    pub fn cut_selected(&self) {
        let items: Vec<PathBuf> = self.selected_entries().into_iter().filter(|e| e.trash_key.is_none() && e.archive_inner.is_none()).map(|e| e.path).collect();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        *self.clipboard.borrow_mut() = Some((Transfer::Move, items));
        self.toast_overlay.add_toast(adw::Toast::new(&format!("Cut {n} item(s)")));
    }

    pub fn paste_here(&self) {
        let Location::Dir(dest) = self.inner.borrow().location.clone() else {
            self.toast_overlay.add_toast(adw::Toast::new("Cannot paste into this view"));
            return;
        };
        let Some((kind, sources)) = self.clipboard.borrow().clone() else {
            return;
        };
        if kind == Transfer::Move {
            self.clipboard.borrow_mut().take();
        }
        let (tx, rx) = mpsc::channel();
        ops::spawn_transfer(kind, sources, dest, tx);
        self.track_background_op(rx);
    }

    pub fn delete_selected(&self, permanent: bool) {
        let loc = self.inner.borrow().location.clone();
        if matches!(loc, Location::Trash) {
            let keys: Vec<String> = self.selected_entries().into_iter().filter_map(|e| e.trash_key).collect();
            if keys.is_empty() {
                return;
            }
            let count = keys.len();
            let pane = self.clone();
            dialogs::show_confirm_destructive(
                &self.window,
                "Delete from Trash?",
                &format!("Permanently delete {count} selected item(s)? This cannot be undone."),
                "Delete Permanently",
                move || {
                    let (tx, rx) = mpsc::channel();
                    let k = keys.clone();
                    std::thread::spawn(move || {
                        let msg = match rf_linux::recycle::delete_by_keys(&k) {
                            Ok(()) => OpMsg::Done { ok: true, message: format!("Deleted {count} item(s) permanently") },
                            Err(e) => OpMsg::Done { ok: false, message: format!("Delete failed: {e:#}") },
                        };
                        let _ = tx.send(msg);
                    });
                    pane.track_background_op(rx);
                },
            );
            return;
        }

        let paths: Vec<PathBuf> = self.selected_entries().into_iter().filter(|e| e.archive_inner.is_none()).map(|e| e.path).collect();
        if paths.is_empty() {
            return;
        }
        if permanent {
            let pane = self.clone();
            let count = paths.len();
            dialogs::show_confirm_destructive(
                &self.window,
                "Delete Permanently?",
                &format!("Permanently delete {count} item(s)? This bypasses Trash and cannot be undone."),
                "Delete Permanently",
                move || {
                    let (tx, rx) = mpsc::channel();
                    ops::spawn_delete(paths.clone(), true, tx);
                    pane.track_background_op(rx);
                },
            );
        } else {
            let (tx, rx) = mpsc::channel();
            ops::spawn_delete(paths, false, tx);
            self.track_background_op(rx);
        }
    }

    fn restore_selected_trash(&self) {
        let selected: Vec<rf_linux::recycle::RecycleItem> = self
            .selected_entries()
            .into_iter()
            .filter_map(|e| {
                Some(rf_linux::recycle::RecycleItem {
                    name: e.name,
                    original_location: e.trash_orig_loc.unwrap_or_default(),
                    deleted_ms: e.modified_ms,
                    size: e.size,
                    parsing_path: e.trash_key?,
                    is_dir: e.is_dir,
                })
            })
            .collect();
        if selected.is_empty() {
            return;
        }
        let count = selected.len();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let msg = match rf_linux::recycle::restore(&selected) {
                Ok(()) => OpMsg::Done { ok: true, message: format!("Restored {count} item(s) from Trash") },
                Err(e) => OpMsg::Done { ok: false, message: format!("Restore failed: {e:#}") },
            };
            let _ = tx.send(msg);
        });
        self.track_background_op(rx);
    }

    fn prompt_empty_trash(&self) {
        let pane = self.clone();
        dialogs::show_confirm_destructive(
            &self.window,
            "Empty Trash?",
            "All items in Trash will be permanently deleted. This cannot be undone.",
            "Empty Trash",
            move || {
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let msg = match rf_linux::recycle::empty(true) {
                        Ok(()) => OpMsg::Done { ok: true, message: "Trash emptied".to_string() },
                        Err(e) => OpMsg::Done { ok: false, message: format!("Failed to empty Trash: {e:#}") },
                    };
                    let _ = tx.send(msg);
                });
                pane.track_background_op(rx);
            },
        );
    }

    fn extract_archive_here(&self, archive: PathBuf) {
        let Some(dest) = archive.parent().map(Path::to_path_buf) else { return };
        let (tx, rx) = mpsc::channel();
        ops::spawn_extract_archive(archive, dest, tx);
        self.track_background_op(rx);
    }

    pub fn prompt_rename(&self) {
        let sel = self.selected_entries();
        if sel.len() != 1 || sel[0].trash_key.is_some() || sel[0].archive_inner.is_some() {
            return;
        }
        let target = sel[0].path.clone();
        let current_name = sel[0].name.clone();
        let pane = self.clone();
        dialogs::show_text_prompt(&self.window, "Rename Item", &current_name, "Rename", move |new_name| {
            let (tx, rx) = mpsc::channel();
            let src = target.clone();
            std::thread::spawn(move || {
                let msg = match rf_linux::fileops::rename(&src, &new_name) {
                    Ok(_) => OpMsg::Done { ok: true, message: format!("Renamed to {new_name}") },
                    Err(e) => OpMsg::Done { ok: false, message: format!("Rename failed: {e:#}") },
                };
                let _ = tx.send(msg);
            });
            pane.track_background_op(rx);
        });
    }

    pub fn prompt_new_folder(&self) {
        let Location::Dir(dir) = self.inner.borrow().location.clone() else {
            return;
        };
        let pane = self.clone();
        dialogs::show_text_prompt(&self.window, "New Folder", "New Folder", "Create", move |name| {
            let (tx, rx) = mpsc::channel();
            let base = dir.clone();
            std::thread::spawn(move || {
                let msg = match rf_linux::fileops::new_folder(&base, &name) {
                    Ok(_) => OpMsg::Done { ok: true, message: format!("Created folder {name}") },
                    Err(e) => OpMsg::Done { ok: false, message: format!("Create folder failed: {e:#}") },
                };
                let _ = tx.send(msg);
            });
            pane.track_background_op(rx);
        });
    }

    fn create_symlinks(&self) {
        let targets: Vec<PathBuf> = self.selected_entries().into_iter().filter(|e| e.trash_key.is_none() && e.archive_inner.is_none()).map(|e| e.path).collect();
        if targets.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut made = 0usize;
            for target in targets {
                let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else { continue };
                let base = format!("Link to {}", name.to_string_lossy());
                let mut link = parent.join(&base);
                let mut n = 2;
                while link.symlink_metadata().is_ok() {
                    link = parent.join(format!("{base} ({n})"));
                    n += 1;
                }
                if std::os::unix::fs::symlink(&target, &link).is_ok() {
                    made += 1;
                }
            }
            let _ = tx.send(OpMsg::Done {
                ok: made > 0,
                message: format!("Created {made} symbolic link(s)"),
            });
        });
        self.track_background_op(rx);
    }

    pub fn open_terminal(&self) {
        let sel = self.selected_entries();
        let target = if sel.len() == 1 && sel[0].is_dir && sel[0].archive_inner.is_none() && sel[0].trash_key.is_none() {
            Some(sel[0].path.clone())
        } else {
            self.inner.borrow().location.dir_path().map(Path::to_path_buf)
        };
        let Some(dir) = target else { return };
        std::thread::spawn(move || {
            if let Err(e) = rf_linux::shell::open_terminal(&dir) {
                eprintln!("terminal {}: {e:#}", dir.display());
            }
        });
    }

    pub fn open_properties(&self) {
        let sel = self.selected_entries();
        let path = if sel.len() == 1 && sel[0].trash_key.is_none() && sel[0].archive_inner.is_none() {
            sel[0].path.clone()
        } else if let Location::Dir(d) = self.inner.borrow().location.clone() {
            d
        } else {
            return;
        };
        let pane = self.clone();
        dialogs::show_properties(&self.window, &self.toast_overlay, path, Rc::new(move || pane.refresh()));
    }

    fn track_background_op(&self, rx: mpsc::Receiver<OpMsg>) {
        self.progress_bar.set_visible(true);
        self.progress_bar.set_fraction(0.0);
        let pane = self.clone();
        glib::timeout_add_local(Duration::from_millis(32), move || {
            let mut done_msg = None;
            let mut latest_prog = None;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    OpMsg::Progress { fraction, label } => latest_prog = Some((fraction, label)),
                    OpMsg::Done { ok, message } => done_msg = Some((ok, message)),
                }
            }
            if let Some((frac, label)) = latest_prog {
                pane.progress_bar.set_fraction(frac);
                pane.status_label.set_text(&label);
            }
            if let Some((_, msg)) = done_msg {
                pane.progress_bar.set_visible(false);
                pane.toast_overlay.add_toast(adw::Toast::new(&msg));
                pane.refresh();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
}

fn build_column_view(selection: &gtk::MultiSelection) -> gtk::ColumnView {
    let cv = gtk::ColumnView::builder()
        .model(selection)
        .show_column_separators(false)
        .show_row_separators(false)
        .build();
    cv.add_css_class("data-table");

    // Name column
    let name_factory = gtk::SignalListItemFactory::new();
    name_factory.connect_setup(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let hbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_start(6)
            .margin_end(6)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        let icon = gtk::Image::builder().pixel_size(20).build();
        let link_badge = gtk::Image::builder()
            .icon_name("emblem-symbolic-link")
            .pixel_size(12)
            .visible(false)
            .build();
        let label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .hexpand(true)
            .build();
        hbox.append(&icon);
        hbox.append(&link_badge);
        hbox.append(&label);
        item.set_child(Some(&hbox));
    });
    name_factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(hbox) = item.child().and_then(|w| w.downcast::<gtk::Box>().ok()) else { return };
        let data = fitem.data();
        if let Some(icon) = hbox.first_child().and_then(|w| w.downcast::<gtk::Image>().ok()) {
            icon.set_icon_name(Some(&data.icon_name));
            if let Some(badge) = icon.next_sibling().and_then(|w| w.downcast::<gtk::Image>().ok()) {
                badge.set_visible(data.is_symlink);
                if let Some(label) = badge.next_sibling().and_then(|w| w.downcast::<gtk::Label>().ok()) {
                    label.set_text(&data.name);
                }
            }
        }
    });
    let name_col = gtk::ColumnViewColumn::builder()
        .title("Name")
        .factory(&name_factory)
        .expand(true)
        .resizable(true)
        .build();
    cv.append_column(&name_col);

    // Size column
    let size_factory = gtk::SignalListItemFactory::new();
    size_factory.connect_setup(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let label = gtk::Label::builder().xalign(1.0).margin_end(12).build();
        label.add_css_class("dim-label");
        label.add_css_class("numeric");
        item.set_child(Some(&label));
    });
    size_factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(label) = item.child().and_then(|w| w.downcast::<gtk::Label>().ok()) else { return };
        label.set_text(&fitem.data().size_text);
    });
    let size_col = gtk::ColumnViewColumn::builder()
        .title("Size")
        .factory(&size_factory)
        .fixed_width(110)
        .resizable(true)
        .build();
    cv.append_column(&size_col);

    // Modified column
    let date_factory = gtk::SignalListItemFactory::new();
    date_factory.connect_setup(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let label = gtk::Label::builder().xalign(0.0).margin_end(12).build();
        label.add_css_class("dim-label");
        label.add_css_class("numeric");
        item.set_child(Some(&label));
    });
    date_factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(label) = item.child().and_then(|w| w.downcast::<gtk::Label>().ok()) else { return };
        label.set_text(&fitem.data().date_text);
    });
    let date_col = gtk::ColumnViewColumn::builder()
        .title("Modified")
        .factory(&date_factory)
        .fixed_width(155)
        .resizable(true)
        .build();
    cv.append_column(&date_col);

    cv
}

fn build_grid_view(selection: &gtk::MultiSelection) -> gtk::GridView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(8)
            .margin_end(8)
            .width_request(112)
            .halign(gtk::Align::Center)
            .build();
        let icon = gtk::Image::builder().pixel_size(48).halign(gtk::Align::Center).build();
        let label = gtk::Label::builder()
            .lines(2)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .justify(gtk::Justification::Center)
            .max_width_chars(14)
            .build();
        vbox.append(&icon);
        vbox.append(&label);
        item.set_child(Some(&vbox));
    });
    factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(vbox) = item.child().and_then(|w| w.downcast::<gtk::Box>().ok()) else { return };
        let data = fitem.data();
        if let Some(icon) = vbox.first_child().and_then(|w| w.downcast::<gtk::Image>().ok()) {
            icon.set_icon_name(Some(&data.icon_name));
            if let Some(label) = icon.next_sibling().and_then(|w| w.downcast::<gtk::Label>().ok()) {
                label.set_text(&data.name);
            }
        }
    });

    gtk::GridView::builder()
        .model(selection)
        .factory(&factory)
        .min_columns(2)
        .max_columns(12)
        .build()
}
