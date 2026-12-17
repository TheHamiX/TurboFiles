// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::{Cell, RefCell};
use std::fs::OpenOptions;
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
use crate::inspector;
use crate::model::{
    EntryData, FileItem, SortKey, format_size, is_previewable_image, natural_cmp, sort_entries,
};
use crate::ops::{self, ClipboardState, ListMsg, Location, OpMsg};
use crate::settings::DEFAULT_ICON_SIZE;
use crate::thumbs::ThumbCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    List,
    Grid,
}

#[derive(Clone, Debug)]
enum UndoAction {
    Rename { current: PathBuf, original_name: String },
    Created(Vec<PathBuf>),
    Trashed(Vec<PathBuf>),
}

pub struct PaneCallbacks {
    pub on_location_changed: Box<dyn Fn(&Location)>,
    pub on_open_new_tab: Box<dyn Fn(Location)>,
    pub on_focus: Box<dyn Fn()>,
    pub on_selection_changed: Box<dyn Fn(Option<EntryData>, usize, u64)>,
    pub on_bookmark_dir: Box<dyn Fn(PathBuf)>,
    pub on_toggle_star: Box<dyn Fn(Vec<PathBuf>)>,
}

struct Inner {
    location: Location,
    history: Vec<Location>,
    history_idx: usize,
    entries: Vec<EntryData>,
    filter_text: String,
    sort_key: SortKey,
    sort_desc: bool,
    show_hidden: bool,
    view_mode: ViewMode,
    gen_id: u64,
    cancel: Arc<AtomicBool>,
    loading: bool,
    load_error: Option<String>,
    last_elapsed_ms: Option<f64>,
    watch: Option<rf_linux::watch::DirWatch>,
}

type ItemCtxHandler = Rc<RefCell<Option<Rc<dyn Fn(u32, &gtk::Widget, f64, f64)>>>>;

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
    inline_path_sep: gtk::Separator,
    pub search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    filter_bar: gtk::SearchBar,
    filter_entry: gtk::SearchEntry,
    banner: adw::Banner,
    status_label: gtk::Label,
    perf_badge: gtk::Label,
    progress_bar: gtk::ProgressBar,
    empty_status: adw::StatusPage,
    clipboard: ClipboardState,
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    callbacks: Rc<PaneCallbacks>,
    suppress_search: Rc<Cell<bool>>,
    suppress_sort: Rc<Cell<bool>>,
    grid_icon_size: Rc<Cell<i32>>,
    undo_stack: Rc<RefCell<Vec<UndoAction>>>,
    active_popover: Rc<RefCell<Option<gtk::PopoverMenu>>>,
    item_ctx_handler: ItemCtxHandler,
}

impl FilePane {
    pub fn new(
        initial: Location,
        clipboard: ClipboardState,
        thumbs: ThumbCache,
        initial_icon_size: i32,
        window: adw::ApplicationWindow,
        toast_overlay: adw::ToastOverlay,
        callbacks: PaneCallbacks,
    ) -> Self {
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();
        root.add_css_class("pane-box");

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
            .spacing(4)
            .valign(gtk::Align::Center)
            .build();
        breadcrumb_box.add_css_class("crumb-bar");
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

        // Recursive parallel search bar (Ctrl+F)
        let search_entry = gtk::SearchEntry::builder()
            .hexpand(true)
            .placeholder_text("Parallel Turbo Search across subfolders… (Esc to close)")
            .build();
        let search_bar = gtk::SearchBar::builder()
            .child(&search_entry)
            .show_close_button(true)
            .build();
        search_bar.connect_entry(&search_entry);

        // Instant in-memory filter bar (Ctrl+I)
        let filter_entry = gtk::SearchEntry::builder()
            .hexpand(true)
            .placeholder_text("Quick filter items in this view… (Ctrl+I)")
            .build();
        let filter_bar = gtk::SearchBar::builder()
            .child(&filter_entry)
            .show_close_button(true)
            .build();
        filter_bar.connect_entry(&filter_entry);

        // Context banner (Trash / Archive actions)
        let banner = adw::Banner::builder().revealed(false).build();

        // Model & Virtualized Views (SortListModel powers clickable ColumnView headers + syncs GridView)
        let store = gio::ListStore::new::<FileItem>();
        let sort_model = gtk::SortListModel::new(Some(store.clone()), None::<gtk::Sorter>);
        let selection = gtk::MultiSelection::new(Some(sort_model.clone()));
        let grid_icon_size = Rc::new(Cell::new(initial_icon_size.clamp(48, 144)));
        let item_ctx_handler: ItemCtxHandler = Rc::new(RefCell::new(None));

        let (column_view, col_map) = build_column_view(&selection, thumbs.clone(), item_ctx_handler.clone());
        sort_model.set_sorter(column_view.sorter().as_ref());
        let list_scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&column_view)
            .build();

        let grid_view = build_grid_view(&selection, thumbs.clone(), grid_icon_size.clone(), item_ctx_handler.clone());
        let grid_scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&grid_view)
            .build();

        let empty_status = adw::StatusPage::builder()
            .icon_name("folder-symbolic")
            .title("Folder is Empty")
            .build();
        empty_status.add_css_class("status-page");

        let view_stack = gtk::Stack::builder()
            .hexpand(true)
            .vexpand(true)
            .build();
        view_stack.add_named(&list_scroll, Some("list"));
        view_stack.add_named(&grid_scroll, Some("grid"));
        view_stack.add_named(&empty_status, Some("empty"));
        view_stack.set_visible_child_name("list");

        // Floating Nautilus-style bottom-right status pill over the view
        let floating_status = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .margin_end(12)
            .margin_bottom(10)
            .build();
        floating_status.add_css_class("floating-status-bar");

        let status_label = gtk::Label::builder()
            .xalign(0.0)
            .label("Loading…")
            .build();
        status_label.add_css_class("caption");

        let perf_badge = gtk::Label::builder()
            .label("")
            .visible(false)
            .valign(gtk::Align::Center)
            .build();
        perf_badge.add_css_class("perf-pill");
        perf_badge.add_css_class("numeric");

        let progress_bar = gtk::ProgressBar::builder()
            .visible(false)
            .valign(gtk::Align::Center)
            .width_request(140)
            .build();
        floating_status.append(&status_label);
        floating_status.append(&progress_bar);
        floating_status.append(&perf_badge);

        let view_overlay = gtk::Overlay::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&view_stack)
            .build();
        view_overlay.add_overlay(&floating_status);

        // Inline pathbar is hidden in single-pane mode (HeaderBar hosts the Nautilus Pathbar);
        // it is revealed automatically when Dual/Split View is active.
        path_stack.set_visible(false);
        top_sep.set_visible(false);

        root.append(&path_stack);
        root.append(&top_sep);
        root.append(&search_bar);
        root.append(&filter_bar);
        root.append(&banner);
        root.append(&view_overlay);

        let inner = Rc::new(RefCell::new(Inner {
            location: initial.clone(),
            history: vec![initial.clone()],
            history_idx: 0,
            entries: Vec::new(),
            filter_text: String::new(),
            sort_key: SortKey::Name,
            sort_desc: false,
            show_hidden: false,
            view_mode: ViewMode::List,
            gen_id: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            loading: true,
            load_error: None,
            last_elapsed_ms: None,
            watch: None,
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
            inline_path_sep: top_sep,
            search_bar,
            search_entry,
            filter_bar,
            filter_entry,
            banner,
            status_label,
            perf_badge,
            progress_bar,
            empty_status,
            clipboard,
            window,
            toast_overlay,
            callbacks: Rc::new(callbacks),
            suppress_search: Rc::new(Cell::new(false)),
            suppress_sort: Rc::new(Cell::new(false)),
            grid_icon_size,
            undo_stack: Rc::new(RefCell::new(Vec::new())),
            active_popover: Rc::new(RefCell::new(None)),
            item_ctx_handler,
        };

        pane.wire_events(edit_path_btn, cancel_path_btn, col_map);
        pane.navigate_internal(initial, false);
        pane
    }

    fn wire_events(
        &self,
        edit_path_btn: gtk::Button,
        cancel_path_btn: gtk::Button,
        _col_map: Vec<(gtk::ColumnViewColumn, SortKey)>,
    ) {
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
            pane_act.navigate_path_text(&raw);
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

        // Instant in-memory filter
        let pane_filter = self.clone();
        self.filter_entry.connect_search_changed(move |fe| {
            let text = fe.text().trim().to_lowercase();
            pane_filter.inner.borrow_mut().filter_text = text;
            pane_filter.rebuild_store_from_entries();
            pane_filter.apply_visible_view();
            pane_filter.update_status_label();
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

        // Selection status & inspector update
        let pane_sel = self.clone();
        self.selection.connect_selection_changed(move |_, _, _| {
            pane_sel.update_status_label();
            let sel = pane_sel.selected_entries();
            let first = sel.first().cloned();
            let bytes: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            (pane_sel.callbacks.on_selection_changed)(first, sel.len(), bytes);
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
        add_act("quick_look", Box::new(move || p.quick_look()));
        let p = self.clone();
        add_act("open_with", Box::new(move || p.open_with_dialog()));
        let p = self.clone();
        add_act("new_tab", Box::new(move || {
            if let Some(item) = p.selected_entries().into_iter().next()
                && item.is_dir
                && !item.is_virtual()
            {
                (p.callbacks.on_open_new_tab)(Location::Dir(item.path));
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
        add_act("compress", Box::new(move || p.prompt_compress()));
        let p = self.clone();
        add_act("cut", Box::new(move || p.cut_selected()));
        let p = self.clone();
        add_act("copy", Box::new(move || p.copy_selected()));
        let p = self.clone();
        add_act("copy_path", Box::new(move || p.copy_path_to_clipboard()));
        let p = self.clone();
        add_act("paste", Box::new(move || p.paste_here()));
        let p = self.clone();
        add_act("duplicate", Box::new(move || p.duplicate_selected()));
        let p = self.clone();
        add_act("rename", Box::new(move || p.prompt_rename()));
        let p = self.clone();
        add_act("bulk_rename", Box::new(move || p.prompt_bulk_rename()));
        let p = self.clone();
        add_act("new_folder", Box::new(move || p.prompt_new_folder()));
        let p = self.clone();
        add_act("new_file", Box::new(move || p.prompt_new_file()));
        let p = self.clone();
        add_act("symlink", Box::new(move || p.create_symlinks()));
        let p = self.clone();
        add_act("bookmark", Box::new(move || p.bookmark_current_or_selected()));
        let p = self.clone();
        add_act("star", Box::new(move || p.star_selected()));
        let p = self.clone();
        add_act("disk_usage", Box::new(move || p.open_disk_usage()));
        let p = self.clone();
        add_act("terminal", Box::new(move || p.open_terminal()));
        let p = self.clone();
        add_act("trash", Box::new(move || p.delete_selected(false)));
        let p = self.clone();
        add_act("delete", Box::new(move || p.delete_selected(true)));
        let p = self.clone();
        add_act("restore", Box::new(move || p.restore_selected_trash()));
        let p = self.clone();
        add_act("select_all", Box::new(move || p.select_all()));
        let p = self.clone();
        add_act("properties", Box::new(move || p.open_properties()));

        self.root.insert_action_group("pane", Some(&group));

        let build_menu_popover: Rc<dyn Fn(&FilePane, f64, f64, &gtk::Widget)> = Rc::new(move |pane: &FilePane, x: f64, y: f64, source_widget: &gtk::Widget| {
            let loc = pane.inner.borrow().location.clone();
            let sel = pane.selected_entries();
            let has_sel = !sel.is_empty();
            let single = sel.len() == 1;
            let multi = sel.len() >= 2;
            let in_trash = matches!(loc, Location::Trash);
            let in_dir = matches!(loc, Location::Dir(_));
            let in_archive = matches!(loc, Location::Archive { .. });
            let single_dir = single && sel[0].is_dir && !sel[0].is_virtual();
            let single_file = single && !sel[0].is_dir && !sel[0].is_virtual();
            let single_archive = single && !sel[0].is_dir && rf_archive::is_supported(&sel[0].path);
            let can_paste = in_dir && pane.clipboard.borrow().is_some();

            let set_en = |name: &str, en: bool| {
                if let Some(a) = group.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
                    a.set_enabled(en);
                }
            };
            set_en("open", single && !in_trash);
            set_en("quick_look", single);
            set_en("open_with", single_file && in_dir);
            set_en("new_tab", single_dir);
            set_en("extract", single_archive && in_dir);
            set_en("compress", has_sel && in_dir);
            set_en("cut", has_sel && in_dir);
            set_en("copy", has_sel && !in_trash && !in_archive);
            set_en("copy_path", (has_sel || in_dir) && !in_trash);
            set_en("paste", can_paste);
            set_en("duplicate", has_sel && in_dir);
            set_en("rename", single && in_dir);
            set_en("bulk_rename", multi && in_dir);
            set_en("new_folder", in_dir);
            set_en("new_file", in_dir);
            set_en("symlink", has_sel && in_dir);
            set_en("bookmark", in_dir || single_dir);
            set_en("star", has_sel && !in_trash && !in_archive);
            set_en("disk_usage", in_dir || single_dir);
            set_en("terminal", in_dir || single_dir);
            set_en("trash", has_sel && !in_trash && !in_archive);
            set_en("delete", has_sel && !in_archive);
            set_en("restore", has_sel && in_trash);
            set_en("select_all", pane.selection.n_items() > 0);
            let properties_target = (single && !sel[0].is_virtual()) || (!has_sel && in_dir);
            set_en("properties", properties_target && !in_trash && !in_archive);

            let menu = gio::Menu::new();
            if in_trash {
                let s1 = gio::Menu::new();
                if has_sel {
                    s1.append(Some("Restore from Trash"), Some("pane.restore"));
                    s1.append(Some("Delete Permanently"), Some("pane.delete"));
                } else {
                    s1.append(Some("Select All"), Some("pane.select_all"));
                }
                menu.append_section(None, &s1);
            } else {
                if single {
                    let s1 = gio::Menu::new();
                    s1.append(Some("Open"), Some("pane.open"));
                    if single_file && in_dir {
                        s1.append(Some("Open With…"), Some("pane.open_with"));
                    }
                    if single_dir {
                        s1.append(Some("Open in New Tab"), Some("pane.new_tab"));
                    }
                    s1.append(Some("Quick Look (Space)"), Some("pane.quick_look"));
                    if single_archive && in_dir {
                        s1.append(Some("Extract Here"), Some("pane.extract"));
                    }
                    menu.append_section(None, &s1);
                }

                let s2 = gio::Menu::new();
                if has_sel {
                    s2.append(Some("Cut"), Some("pane.cut"));
                    s2.append(Some("Copy"), Some("pane.copy"));
                    s2.append(Some("Duplicate"), Some("pane.duplicate"));
                }
                if in_dir && !has_sel {
                    s2.append(Some("New Folder…"), Some("pane.new_folder"));
                    s2.append(Some("New Empty File…"), Some("pane.new_file"));
                    s2.append(Some("Paste"), Some("pane.paste"));
                } else if in_dir && can_paste {
                    s2.append(Some("Paste"), Some("pane.paste"));
                }
                if !has_sel {
                    s2.append(Some("Select All"), Some("pane.select_all"));
                }
                if has_sel || in_dir {
                    s2.append(Some("Copy Path"), Some("pane.copy_path"));
                }
                if s2.n_items() > 0 {
                    menu.append_section(None, &s2);
                }

                if in_dir {
                    let s3 = gio::Menu::new();
                    if single {
                        s3.append(Some("Rename…"), Some("pane.rename"));
                    }
                    if multi {
                        s3.append(Some("Bulk Rename…"), Some("pane.bulk_rename"));
                    }
                    if has_sel {
                        s3.append(Some("Star / Unstar"), Some("pane.star"));
                        s3.append(Some("Compress to Archive…"), Some("pane.compress"));
                        s3.append(Some("Create Symbolic Link"), Some("pane.symlink"));
                    }
                    if s3.n_items() > 0 {
                        menu.append_section(None, &s3);
                    }

                    let s_tools = gio::Menu::new();
                    if !has_sel || single_dir {
                        s_tools.append(Some("Bookmark Folder"), Some("pane.bookmark"));
                        s_tools.append(Some("Analyze Disk Usage…"), Some("pane.disk_usage"));
                        s_tools.append(Some("Open in Terminal"), Some("pane.terminal"));
                    }
                    if s_tools.n_items() > 0 {
                        menu.append_section(None, &s_tools);
                    }
                }

                if has_sel && !in_archive {
                    let s4 = gio::Menu::new();
                    s4.append(Some("Move to Trash"), Some("pane.trash"));
                    s4.append(Some("Delete Permanently"), Some("pane.delete"));
                    menu.append_section(None, &s4);
                }
                if properties_target && !in_archive {
                    let s5 = gio::Menu::new();
                    s5.append(Some("Properties"), Some("pane.properties"));
                    menu.append_section(None, &s5);
                }
            }

            // Replace any previous popover cleanly before opening a new one.
            if let Some(old) = pane.active_popover.borrow_mut().take() {
                old.unparent();
            }

            let (px, py) = source_widget
                .translate_coordinates(&pane.root, x, y)
                .unwrap_or((x, y));

            let popover = gtk::PopoverMenu::from_model(Some(&menu));
            popover.insert_action_group("pane", Some(&group));
            popover.set_parent(&pane.root);
            popover.set_has_arrow(false);
            popover.set_halign(gtk::Align::Start);
            popover.set_pointing_to(Some(&gdk::Rectangle::new(px as i32, py as i32, 1, 1)));

            // Defer unparenting to idle so GTK finishes activating the clicked GAction first!
            let active_slot = pane.active_popover.clone();
            popover.connect_closed(move |p| {
                let pop = p.clone();
                let slot = active_slot.clone();
                glib::idle_add_local_once(move || {
                    if !pop.is_visible() {
                        let mut guard = slot.borrow_mut();
                        if guard.as_ref().is_some_and(|cur| cur == &pop) {
                            guard.take();
                        }
                        if pop.parent().is_some() {
                            pop.unparent();
                        }
                    }
                });
            });

            *pane.active_popover.borrow_mut() = Some(popover.clone());
            popover.popup();
        });

        // Per-item right click: select the clicked item (preserving multi-selection) and open menu.
        {
            let pane_item = self.clone();
            let builder_item = build_menu_popover.clone();
            *self.item_ctx_handler.borrow_mut() = Some(Rc::new(move |pos, src_widget, x, y| {
                (pane_item.callbacks.on_focus)();
                if !pane_item.selection.is_selected(pos) {
                    pane_item.selection.select_item(pos, true);
                }
                builder_item(&pane_item, x, y, src_widget);
            }));
        }

        // Background right click on empty space: deselect and open folder context menu.
        for view_widget in [
            self.column_view.clone().upcast::<gtk::Widget>(),
            self.grid_view.clone().upcast::<gtk::Widget>(),
        ] {
            let gesture = gtk::GestureClick::builder().button(3).build();
            let pane_ref = self.clone();
            let widget_ref = view_widget.clone();
            let builder = build_menu_popover.clone();
            gesture.connect_pressed(move |_, _, x, y| {
                (pane_ref.callbacks.on_focus)();
                pane_ref.selection.unselect_all();
                builder(&pane_ref, x, y, &widget_ref);
            });
            view_widget.add_controller(gesture);
        }
    }

    pub fn select_all(&self) {
        self.selection.select_all();
    }

    pub fn set_show_inline_pathbar(&self, show: bool) {
        self.path_stack.set_visible(show);
        self.inline_path_sep.set_visible(show);
    }

    pub fn navigate_path_text(&self, raw: &str) {
        let raw = raw.trim();
        if raw.is_empty() {
            return;
        }
        if raw.eq_ignore_ascii_case("trash://") || raw.eq_ignore_ascii_case("trash:///") {
            self.navigate(Location::Trash);
            return;
        }
        if raw.eq_ignore_ascii_case("recent://") || raw.eq_ignore_ascii_case("recent:///") {
            self.navigate(Location::Recent);
            return;
        }
        if raw.eq_ignore_ascii_case("starred://") || raw.eq_ignore_ascii_case("starred:///") {
            self.navigate(Location::Starred);
            return;
        }
        let expanded = if raw == "~" {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
        } else if let Some(rest) = raw.strip_prefix("~/") {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")).join(rest)
        } else {
            PathBuf::from(raw)
        };
        if expanded.is_dir() {
            self.navigate(Location::Dir(expanded));
        } else if expanded.is_file() && rf_archive::is_supported(&expanded) {
            self.navigate(Location::Archive { file: expanded, inner: String::new() });
        } else {
            self.toast_overlay
                .add_toast(adw::Toast::new(&format!("Folder not found: {}", expanded.display())));
        }
    }

    pub fn set_search_query(&self, query: &str) {
        let query = query.trim().to_string();
        let root_opt = {
            let st = self.inner.borrow();
            st.location.dir_path().map(Path::to_path_buf)
        };
        let root_dir = root_opt.unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")));
        if query.is_empty() {
            self.navigate_internal(Location::Dir(root_dir), false);
        } else {
            self.navigate_internal(Location::Search { root: root_dir, query }, false);
        }
    }

    pub fn star_selected(&self) {
        let paths: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_virtual())
            .map(|e| e.path)
            .collect();
        if !paths.is_empty() {
            (self.callbacks.on_toggle_star)(paths);
            if matches!(self.location(), Location::Starred) {
                self.refresh();
            }
        }
    }

    pub fn set_active_visual(&self, active: bool) {
        if active {
            self.root.add_css_class("pane-active");
        } else {
            self.root.remove_css_class("pane-active");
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

    pub fn show_hidden(&self) -> bool {
        self.inner.borrow().show_hidden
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
        if !self.filter_entry.text().is_empty() {
            self.filter_entry.set_text("");
        }
        self.filter_bar.set_search_mode(false);
        self.navigate_internal(loc, push);
    }

    fn navigate_internal(&self, loc: Location, push_history: bool) {
        let (gen_id, cancel, show_hidden) = {
            let mut st = self.inner.borrow_mut();
            st.cancel.store(true, Ordering::Relaxed);
            st.watch = None;
            st.gen_id += 1;
            let cancel = Arc::new(AtomicBool::new(false));
            st.cancel = cancel.clone();
            st.loading = true;
            st.load_error = None;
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
        self.perf_badge.set_visible(false);
        self.empty_status.set_icon_name(Some("content-loading-symbolic"));
        self.empty_status.set_title("Loading…");
        self.empty_status.set_description(None);
        self.apply_visible_view();
        (self.callbacks.on_location_changed)(&loc);
        (self.callbacks.on_selection_changed)(None, 0, 0);

        // Keep the folder live: inotify wakes us when something changes on disk,
        // so external copies, downloads and other programs show up without F5.
        if let Location::Dir(dir) = &loc {
            let (tx, rx) = mpsc::channel::<()>();
            if let Ok(watch) = rf_linux::watch::watch_dir(dir, Duration::from_millis(300), move || {
                let _ = tx.send(());
            }) {
                self.inner.borrow_mut().watch = Some(watch);
                let pane_watch = self.clone();
                glib::timeout_add_local(Duration::from_millis(120), move || {
                    if pane_watch.inner.borrow().gen_id != gen_id {
                        return glib::ControlFlow::Break;
                    }
                    let mut dirty = false;
                    while rx.try_recv().is_ok() {
                        dirty = true;
                    }
                    if dirty {
                        pane_watch.refresh();
                        return glib::ControlFlow::Break;
                    }
                    glib::ControlFlow::Continue
                });
            }
        }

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
                let filter = pane.inner.borrow().filter_text.clone();
                let objects: Vec<FileItem> = new_items
                    .iter()
                    .filter(|e| filter.is_empty() || e.name.to_lowercase().contains(&filter))
                    .cloned()
                    .map(FileItem::new)
                    .collect();
                pane.inner.borrow_mut().entries.extend(new_items);
                if !objects.is_empty() {
                    pane.store.extend_from_slice(&objects);
                }
                pane.apply_visible_view();
                pane.update_status_label();
            }

            if let Some((elapsed_ms, error)) = finished {
                {
                    let mut st = pane.inner.borrow_mut();
                    st.last_elapsed_ms = Some(elapsed_ms);
                    st.loading = false;
                    st.load_error = error.clone();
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
            let filter = st.filter_text.as_str();
            st.entries
                .iter()
                .filter(|e| filter.is_empty() || e.name.to_lowercase().contains(filter))
                .cloned()
                .map(FileItem::new)
                .collect()
        };
        self.store.splice(0, self.store.n_items(), &objects);
    }

    fn apply_visible_view(&self) {
        if self.store.n_items() == 0 {
            let (loading, error, filter_text, location, finished) = {
                let st = self.inner.borrow();
                (
                    st.loading,
                    st.load_error.clone(),
                    st.filter_text.clone(),
                    st.location.clone(),
                    st.last_elapsed_ms.is_some(),
                )
            };
            if loading {
                self.empty_status.set_icon_name(Some("content-loading-symbolic"));
                self.empty_status.set_title("Loading…");
                self.empty_status.set_description(Some("Reading this location…"));
            } else if let Some(err) = error {
                self.empty_status.set_icon_name(Some("dialog-error-symbolic"));
                self.empty_status.set_title("Couldn’t open this location");
                self.empty_status.set_description(Some(&format!("{err}\nTry refreshing or choose another folder.")));
            } else if !filter_text.is_empty() {
                self.empty_status.set_icon_name(Some("edit-find-symbolic"));
                self.empty_status.set_title("No Matching Items");
                self.empty_status.set_description(Some("Try a different filter."));
            } else if finished {
                match &location {
                    Location::Recent => {
                        self.empty_status.set_icon_name(Some("document-open-recent-symbolic"));
                        self.empty_status.set_title("No Recent Files");
                        self.empty_status.set_description(Some("Files you open across GNOME will appear here."));
                    }
                    Location::Starred => {
                        self.empty_status.set_icon_name(Some("starred-symbolic"));
                        self.empty_status.set_title("No Starred Files");
                        self.empty_status.set_description(Some("Right-click any file or folder and choose Star to pin it here."));
                    }
                    Location::Trash => {
                        self.empty_status.set_icon_name(Some("user-trash-symbolic"));
                        self.empty_status.set_title("Trash is Empty");
                        self.empty_status.set_description(Some("Items you move to Trash will appear here."));
                    }
                    Location::Search { .. } => {
                        self.empty_status.set_icon_name(Some("system-search-symbolic"));
                        self.empty_status.set_title("No Results Found");
                        self.empty_status.set_description(Some("Try a broader search."));
                    }
                    _ => {
                        self.empty_status.set_icon_name(Some("folder-symbolic"));
                        self.empty_status.set_title("Folder is Empty");
                        self.empty_status.set_description(Some("Create a folder or file to get started."));
                    }
                }
            } else {
                self.empty_status.set_icon_name(Some("folder-symbolic"));
                self.empty_status.set_title("No Items");
                self.empty_status.set_description(None);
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
                    if i > 0 {
                        let sep = gtk::Label::builder().label("/").build();
                        sep.add_css_class("dim-label");
                        self.breadcrumb_box.append(&sep);
                    }
                    let btn = gtk::Button::builder().label(&label).build();
                    btn.add_css_class("flat");
                    if i + 1 == total {
                        btn.add_css_class("crumb-current");
                    }
                    let pane = self.clone();
                    btn.connect_clicked(move |_| {
                        pane.navigate(Location::Dir(target.clone()));
                    });
                    self.breadcrumb_box.append(&btn);
                }
            }
            Location::Recent => {
                let lbl = gtk::Label::builder().label("Recent").margin_start(6).build();
                lbl.add_css_class("heading");
                self.breadcrumb_box.append(&lbl);
            }
            Location::Starred => {
                let lbl = gtk::Label::builder().label("Starred").margin_start(6).build();
                lbl.add_css_class("heading");
                self.breadcrumb_box.append(&lbl);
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
                        let sep = gtk::Label::builder().label("/").build();
                        sep.add_css_class("dim-label");
                        self.breadcrumb_box.append(&sep);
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
        let shown = self.store.n_items();
        let st = self.inner.borrow();
        let total_all = st.entries.len();
        let elapsed = st.last_elapsed_ms;
        let filtering = !st.filter_text.is_empty();
        drop(st);

        match elapsed {
            Some(ms) if ms < 10.0 => {
                self.perf_badge.set_text(&format!("{ms:.1} ms"));
                self.perf_badge.set_visible(true);
            }
            Some(ms) => {
                self.perf_badge.set_text(&format!("{ms:.0} ms"));
                self.perf_badge.set_visible(true);
            }
            None => self.perf_badge.set_visible(false),
        }

        let sel = self.selected_entries();
        let count_str = if filtering {
            format!("{shown} of {total_all} items")
        } else {
            format!("{shown} items")
        };

        if sel.is_empty() {
            self.status_label.set_text(&count_str);
        } else {
            let bytes: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            let size_part = if bytes > 0 { format!(" ({})", format_size(bytes)) } else { String::new() };
            self.status_label.set_text(&format!("{} selected{size_part} · {count_str}", sel.len()));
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
            Location::Trash | Location::Recent | Location::Starred => {}
        }
    }

    pub fn refresh(&self) {
        let loc = self.inner.borrow().location.clone();
        self.navigate_internal(loc, false);
    }

    pub fn set_show_hidden(&self, show: bool) {
        self.inner.borrow_mut().show_hidden = show;
        self.refresh();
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

    pub fn set_grid_icon_size(&self, px: i32) {
        let clamped = px.clamp(48, 144);
        if self.grid_icon_size.get() == clamped {
            return;
        }
        self.grid_icon_size.set(clamped);
        self.rebuild_store_from_entries();
        self.toast_overlay.add_toast(adw::Toast::new(&format!("Icon size: {clamped} px")));
    }

    pub fn grid_icon_size(&self) -> i32 {
        self.grid_icon_size.get()
    }

    pub fn set_sort(&self, key: SortKey, desc: bool) {
        self.suppress_sort.set(true);
        self.apply_sort_no_header(key, desc);
        if let Some(col) = self.column_for_key(key) {
            let order = if desc { gtk::SortType::Descending } else { gtk::SortType::Ascending };
            self.column_view.sort_by_column(Some(&col), order);
        }
        self.suppress_sort.set(false);
    }

    fn apply_sort_no_header(&self, key: SortKey, desc: bool) {
        {
            let mut st = self.inner.borrow_mut();
            st.sort_key = key;
            st.sort_desc = desc;
            sort_entries(&mut st.entries, key, desc);
        }
        self.rebuild_store_from_entries();
    }

    fn column_for_key(&self, key: SortKey) -> Option<gtk::ColumnViewColumn> {
        let idx = match key {
            SortKey::Name => 0,
            SortKey::Type => 1,
            SortKey::Size => 2,
            SortKey::Modified => 3,
        };
        self.column_view.columns().item(idx).and_then(|o| o.downcast::<gtk::ColumnViewColumn>().ok())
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
        if active {
            self.filter_bar.set_search_mode(false);
        }
        self.search_bar.set_search_mode(active);
        if active {
            self.search_entry.grab_focus();
        }
    }

    pub fn toggle_filter(&self) {
        let active = !self.filter_bar.is_search_mode();
        if active {
            self.search_bar.set_search_mode(false);
        } else {
            self.filter_entry.set_text("");
        }
        self.filter_bar.set_search_mode(active);
        if active {
            self.filter_entry.grab_focus();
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
                if let Some(item) = self.selection.item(pos).and_then(|o| o.downcast::<FileItem>().ok()) {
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
        let Some(item) = self.selection.item(pos).and_then(|o| o.downcast::<FileItem>().ok()) else {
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

    pub fn open_with_dialog(&self) {
        let sel = self.selected_entries();
        let Some(entry) = sel.into_iter().next() else {
            return;
        };
        if entry.is_dir || entry.is_virtual() {
            return;
        }
        dialogs::show_open_with_dialog(&self.window, entry.path, &self.toast_overlay);
    }

    pub fn quick_look(&self) {
        let sel = self.selected_entries();
        let Some(first) = sel.into_iter().next() else {
            self.toast_overlay.add_toast(adw::Toast::new("Select an item to preview"));
            return;
        };
        inspector::show_quick_look(&self.window, &first);
    }

    pub fn copy_selected(&self) {
        let items: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_virtual())
            .map(|e| e.path)
            .collect();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        *self.clipboard.borrow_mut() = Some((Transfer::Copy, items));
        self.toast_overlay.add_toast(adw::Toast::new(&format!("Copied {n} item(s)")));
    }

    pub fn cut_selected(&self) {
        let items: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_virtual())
            .map(|e| e.path)
            .collect();
        if items.is_empty() {
            return;
        }
        let n = items.len();
        *self.clipboard.borrow_mut() = Some((Transfer::Move, items));
        self.toast_overlay.add_toast(adw::Toast::new(&format!("Cut {n} item(s)")));
    }

    pub fn copy_path_to_clipboard(&self) {
        let sel = self.selected_entries();
        let text = if !sel.is_empty() {
            sel.into_iter()
                .filter(|e| e.trash_key.is_none())
                .map(|e| e.path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        } else if let Some(dir) = self.inner.borrow().location.dir_path() {
            dir.display().to_string()
        } else {
            return;
        };
        if text.is_empty() {
            return;
        }
        if let Some(disp) = gdk::Display::default() {
            disp.clipboard().set_text(&text);
            self.toast_overlay.add_toast(adw::Toast::new("Copied path(s) to system clipboard"));
        }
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

    pub fn duplicate_selected(&self) {
        let Location::Dir(dest) = self.inner.borrow().location.clone() else {
            return;
        };
        let sources: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_virtual())
            .map(|e| e.path)
            .collect();
        if sources.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        ops::spawn_transfer(Transfer::Copy, sources, dest, tx);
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

        let paths: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .filter(|e| e.archive_inner.is_none())
            .map(|e| e.path)
            .collect();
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
            self.undo_stack.borrow_mut().push(UndoAction::Trashed(paths.clone()));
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

    pub fn prompt_compress(&self) {
        let Location::Dir(dest_dir) = self.inner.borrow().location.clone() else {
            return;
        };
        let sel = self.selected_entries();
        let sources: Vec<PathBuf> = sel
            .iter()
            .filter(|e| !e.is_virtual())
            .map(|e| e.path.clone())
            .collect();
        if sources.is_empty() {
            return;
        }
        let stem = if sel.len() == 1 {
            sel[0]
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| sel[0].name.clone())
        } else {
            dest_dir
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Archive".to_string())
        };
        let pane = self.clone();
        dialogs::show_compress_dialog(&self.window, &stem, dest_dir, sources, move |srcs, archive, fmt, level| {
            let (tx, rx) = mpsc::channel();
            ops::spawn_compress_archive(srcs, archive, fmt, level, tx);
            pane.track_background_op(rx);
        });
    }

    pub fn prompt_rename(&self) {
        let sel = self.selected_entries();
        if sel.len() >= 2 {
            self.prompt_bulk_rename();
            return;
        }
        if sel.len() != 1 || sel[0].is_virtual() {
            return;
        }
        let target = sel[0].path.clone();
        let current_name = sel[0].name.clone();
        let pane = self.clone();
        let init_name = current_name.clone();
        dialogs::show_text_prompt(&self.window, "Rename Item", &init_name, "Rename", move |new_name| {
            let (tx, rx) = mpsc::channel();
            let src = target.clone();
            let orig = current_name.clone();
            let undo_stack = pane.undo_stack.clone();
            std::thread::spawn(move || {
                let (ok, message, new_path) = match rf_linux::fileops::rename(&src, &new_name) {
                    Ok(_) => (true, format!("Renamed to {new_name}"), Some(src.with_file_name(&new_name))),
                    Err(e) => (false, format!("Rename failed: {e:#}"), None),
                };
                let _ = tx.send((ok, message, new_path, orig));
            });

            pane.progress_bar.set_visible(true);
            let p_ref = pane.clone();
            glib::timeout_add_local(Duration::from_millis(20), move || {
                if let Ok((ok, message, new_path, orig_name)) = rx.try_recv() {
                    p_ref.progress_bar.set_visible(false);
                    if ok && let Some(np) = new_path {
                        undo_stack.borrow_mut().push(UndoAction::Rename {
                            current: np,
                            original_name: orig_name,
                        });
                    }
                    p_ref.toast_overlay.add_toast(adw::Toast::new(&message));
                    p_ref.refresh();
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        });
    }

    pub fn prompt_bulk_rename(&self) {
        let sel: Vec<EntryData> = self
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_virtual())
            .collect();
        if sel.len() < 2 {
            self.toast_overlay.add_toast(adw::Toast::new("Select 2 or more items for Bulk Rename"));
            return;
        }
        let pane = self.clone();
        dialogs::show_bulk_rename_dialog(
            &self.window,
            &self.toast_overlay,
            sel,
            Rc::new(move || pane.refresh()),
        );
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
                let res = rf_linux::fileops::new_folder(&base, &name);
                let _ = tx.send(res.map_err(|e| format!("{e:#}")));
            });
            let p_ref = pane.clone();
            let undo_stack = pane.undo_stack.clone();
            glib::timeout_add_local(Duration::from_millis(16), move || {
                if let Ok(res) = rx.try_recv() {
                    match res {
                        Ok(created) => {
                            undo_stack.borrow_mut().push(UndoAction::Created(vec![created.clone()]));
                            let n = created.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            p_ref.toast_overlay.add_toast(adw::Toast::new(&format!("Created folder {n}")));
                        }
                        Err(e) => {
                            p_ref.toast_overlay.add_toast(adw::Toast::new(&format!("Create folder failed: {e}")));
                        }
                    }
                    p_ref.refresh();
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        });
    }

    pub fn prompt_new_file(&self) {
        let Location::Dir(dir) = self.inner.borrow().location.clone() else {
            return;
        };
        let pane = self.clone();
        dialogs::show_text_prompt(&self.window, "New Empty File", "untitled.txt", "Create", move |name| {
            if name.contains('/') || name == "." || name == ".." {
                pane.toast_overlay.add_toast(adw::Toast::new("Invalid file name"));
                return;
            }
            let target = dir.join(&name);
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let res = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                    .map(|_| target)
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            let p_ref = pane.clone();
            let undo_stack = pane.undo_stack.clone();
            glib::timeout_add_local(Duration::from_millis(16), move || {
                if let Ok(res) = rx.try_recv() {
                    match res {
                        Ok(created) => {
                            undo_stack.borrow_mut().push(UndoAction::Created(vec![created.clone()]));
                            let n = created.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            p_ref.toast_overlay.add_toast(adw::Toast::new(&format!("Created {n}")));
                        }
                        Err(e) => {
                            p_ref.toast_overlay.add_toast(adw::Toast::new(&format!("Create file failed: {e}")));
                        }
                    }
                    p_ref.refresh();
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        });
    }

    fn create_symlinks(&self) {
        let targets: Vec<PathBuf> = self
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_virtual())
            .map(|e| e.path)
            .collect();
        if targets.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut made = Vec::new();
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
                    made.push(link);
                }
            }
            let _ = tx.send(made);
        });
        let p_ref = self.clone();
        let undo_stack = self.undo_stack.clone();
        glib::timeout_add_local(Duration::from_millis(16), move || {
            if let Ok(made) = rx.try_recv() {
                let count = made.len();
                if count > 0 {
                    undo_stack.borrow_mut().push(UndoAction::Created(made));
                }
                p_ref.toast_overlay.add_toast(adw::Toast::new(&format!("Created {count} symbolic link(s)")));
                p_ref.refresh();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    pub fn undo(&self) {
        let Some(action) = self.undo_stack.borrow_mut().pop() else {
            self.toast_overlay.add_toast(adw::Toast::new("Nothing to undo"));
            return;
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let msg = match action {
                UndoAction::Rename { current, original_name } => match rf_linux::fileops::rename(&current, &original_name) {
                    Ok(_) => OpMsg::Done { ok: true, message: format!("Restored name {original_name}") },
                    Err(e) => OpMsg::Done { ok: false, message: format!("Undo rename failed: {e:#}") },
                },
                UndoAction::Created(paths) => match rf_linux::fileops::delete(&paths, false) {
                    Ok(_) => OpMsg::Done { ok: true, message: format!("Moved {} created item(s) to Trash", paths.len()) },
                    Err(e) => OpMsg::Done { ok: false, message: format!("Undo create failed: {e:#}") },
                },
                UndoAction::Trashed(paths) => {
                    let wanted: std::collections::HashSet<String> = paths.iter().map(|p| p.display().to_string()).collect();
                    match rf_linux::recycle::list() {
                        Ok(all) => {
                            let matching: Vec<_> = all
                                .into_iter()
                                .filter(|item| wanted.contains(&item.original_location))
                                .collect();
                            if matching.is_empty() {
                                OpMsg::Done { ok: false, message: "Trashed items not found to restore".to_string() }
                            } else {
                                let cnt = matching.len();
                                match rf_linux::recycle::restore(&matching) {
                                    Ok(()) => OpMsg::Done { ok: true, message: format!("Restored {cnt} item(s) from Trash") },
                                    Err(e) => OpMsg::Done { ok: false, message: format!("Undo trash failed: {e:#}") },
                                }
                            }
                        }
                        Err(e) => OpMsg::Done { ok: false, message: format!("Undo trash failed: {e:#}") },
                    }
                }
            };
            let _ = tx.send(msg);
        });
        self.track_background_op(rx);
    }

    pub fn bookmark_current_or_selected(&self) {
        let sel = self.selected_entries();
        let target = if sel.len() == 1 && sel[0].is_dir && !sel[0].is_virtual() {
            Some(sel[0].path.clone())
        } else if let Location::Dir(d) = self.inner.borrow().location.clone() {
            Some(d)
        } else {
            None
        };
        if let Some(dir) = target {
            (self.callbacks.on_bookmark_dir)(dir);
        }
    }

    pub fn open_disk_usage(&self) {
        let sel = self.selected_entries();
        let target = if sel.len() == 1 && sel[0].is_dir && !sel[0].is_virtual() {
            Some(sel[0].path.clone())
        } else {
            self.inner.borrow().location.dir_path().map(Path::to_path_buf)
        };
        let Some(dir) = target else { return };
        let pane = self.clone();
        dialogs::show_disk_usage_dialog(&self.window, dir, Rc::new(move |next_dir| {
            pane.navigate(Location::Dir(next_dir));
        }));
    }

    pub fn open_terminal(&self) {
        let sel = self.selected_entries();
        let target = if sel.len() == 1 && sel[0].is_dir && !sel[0].is_virtual() {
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
        let path = match sel.as_slice() {
            [entry] if !entry.is_virtual() => entry.path.clone(),
            [] => match self.inner.borrow().location.clone() {
                Location::Dir(dir) => dir,
                _ => return,
            },
            _ => return,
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

fn bind_entry_icon(thumbs: &ThumbCache, icon: &gtk::Image, data: &EntryData, px: i32) {
    if !data.is_dir && !data.is_virtual() && is_previewable_image(&data.path) {
        thumbs.bind_image(icon, data.path.clone(), data.modified_ms, px, &data.icon_name);
    } else {
        unsafe {
            icon.set_data::<(PathBuf, i32)>("rusfiles-thumb-path", (PathBuf::new(), 0));
        }
        icon.remove_css_class("thumb-image");
        icon.set_icon_name(Some(&data.icon_name));
    }
}

fn attach_item_right_click(
    widget: &impl IsA<gtk::Widget>,
    list_item: &gtk::ListItem,
    handler: ItemCtxHandler,
) {
    let gesture = gtk::GestureClick::builder().button(3).build();
    let weak_item = list_item.downgrade();
    let widget_ref = widget.clone().upcast::<gtk::Widget>();
    gesture.connect_pressed(move |g, _, x, y| {
        if let Some(li) = weak_item.upgrade() {
            let pos = li.position();
            if pos != gtk::INVALID_LIST_POSITION {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(cb) = handler.borrow().as_ref().cloned() {
                    cb(pos, &widget_ref, x, y);
                }
            }
        }
    });
    widget.add_controller(gesture);
}

fn build_column_view(
    selection: &gtk::MultiSelection,
    thumbs: ThumbCache,
    item_ctx: ItemCtxHandler,
) -> (gtk::ColumnView, Vec<(gtk::ColumnViewColumn, SortKey)>) {
    let cv = gtk::ColumnView::builder()
        .model(selection)
        .show_column_separators(false)
        .show_row_separators(false)
        .build();
    cv.add_css_class("data-table");

    let mut cols = Vec::new();

    // Name column
    let name_factory = gtk::SignalListItemFactory::new();
    let ctx_name = item_ctx.clone();
    name_factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let hbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_start(6)
            .margin_end(6)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        let icon = gtk::Image::builder().pixel_size(24).build();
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
        attach_item_right_click(&hbox, item, ctx_name.clone());
        item.set_child(Some(&hbox));
    });
    let thumbs_col = thumbs.clone();
    name_factory.connect_bind(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(hbox) = item.child().and_then(|w| w.downcast::<gtk::Box>().ok()) else { return };
        let data = fitem.data();
        if let Some(icon) = hbox.first_child().and_then(|w| w.downcast::<gtk::Image>().ok()) {
            bind_entry_icon(&thumbs_col, &icon, &data, 24);
            if let Some(badge) = icon.next_sibling().and_then(|w| w.downcast::<gtk::Image>().ok()) {
                badge.set_visible(data.is_symlink);
                if let Some(label) = badge.next_sibling().and_then(|w| w.downcast::<gtk::Label>().ok()) {
                    label.set_text(&data.name);
                }
            }
        }
    });
    let item_cmp = |obj_a: &glib::Object, obj_b: &glib::Object, f: fn(&EntryData, &EntryData) -> std::cmp::Ordering| -> gtk::Ordering {
        let (Some(fa), Some(fb)) = (obj_a.downcast_ref::<FileItem>(), obj_b.downcast_ref::<FileItem>()) else {
            return gtk::Ordering::Equal;
        };
        let a = fa.data();
        let b = fb.data();
        match f(&a, &b) {
            std::cmp::Ordering::Less => gtk::Ordering::Smaller,
            std::cmp::Ordering::Greater => gtk::Ordering::Larger,
            std::cmp::Ordering::Equal => gtk::Ordering::Equal,
        }
    };

    let name_sorter = gtk::CustomSorter::new(move |oa, ob| {
        item_cmp(oa, ob, |a, b| b.is_dir.cmp(&a.is_dir).then_with(|| natural_cmp(&a.name, &b.name)))
    });
    let name_col = gtk::ColumnViewColumn::builder()
        .title("Name")
        .factory(&name_factory)
        .sorter(&name_sorter)
        .expand(true)
        .resizable(true)
        .build();
    cv.append_column(&name_col);
    cols.push((name_col.clone(), SortKey::Name));

    // Type column
    let type_factory = gtk::SignalListItemFactory::new();
    let ctx_type = item_ctx.clone();
    type_factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let label = gtk::Label::builder()
            .xalign(0.0)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Center)
            .margin_end(8)
            .build();
        label.add_css_class("type-pill");
        attach_item_right_click(&label, item, ctx_type.clone());
        item.set_child(Some(&label));
    });
    type_factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(label) = item.child().and_then(|w| w.downcast::<gtk::Label>().ok()) else { return };
        label.set_text(&fitem.data().type_text);
    });
    let type_sorter = gtk::CustomSorter::new(move |oa, ob| {
        item_cmp(oa, ob, |a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.type_text.to_ascii_lowercase().cmp(&b.type_text.to_ascii_lowercase()))
                .then_with(|| natural_cmp(&a.name, &b.name))
        })
    });
    let type_col = gtk::ColumnViewColumn::builder()
        .title("Type")
        .factory(&type_factory)
        .sorter(&type_sorter)
        .fixed_width(120)
        .resizable(true)
        .build();
    cv.append_column(&type_col);
    cols.push((type_col, SortKey::Type));

    // Size column
    let size_factory = gtk::SignalListItemFactory::new();
    let ctx_size = item_ctx.clone();
    size_factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let label = gtk::Label::builder().xalign(1.0).margin_end(12).build();
        label.add_css_class("dim-label");
        label.add_css_class("numeric");
        attach_item_right_click(&label, item, ctx_size.clone());
        item.set_child(Some(&label));
    });
    size_factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(label) = item.child().and_then(|w| w.downcast::<gtk::Label>().ok()) else { return };
        label.set_text(&fitem.data().size_text);
    });
    let size_sorter = gtk::CustomSorter::new(move |oa, ob| {
        item_cmp(oa, ob, |a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.size.cmp(&b.size)).then_with(|| natural_cmp(&a.name, &b.name)))
    });
    let size_col = gtk::ColumnViewColumn::builder()
        .title("Size")
        .factory(&size_factory)
        .sorter(&size_sorter)
        .fixed_width(105)
        .resizable(true)
        .build();
    cv.append_column(&size_col);
    cols.push((size_col, SortKey::Size));

    // Modified column
    let date_factory = gtk::SignalListItemFactory::new();
    let ctx_date = item_ctx;
    date_factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let label = gtk::Label::builder().xalign(0.0).margin_end(12).build();
        label.add_css_class("dim-label");
        label.add_css_class("numeric");
        attach_item_right_click(&label, item, ctx_date.clone());
        item.set_child(Some(&label));
    });
    date_factory.connect_bind(|_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(label) = item.child().and_then(|w| w.downcast::<gtk::Label>().ok()) else { return };
        label.set_text(&fitem.data().date_text);
    });
    let date_sorter = gtk::CustomSorter::new(move |oa, ob| {
        item_cmp(oa, ob, |a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.modified_ms.cmp(&b.modified_ms))
                .then_with(|| natural_cmp(&a.name, &b.name))
        })
    });
    let date_col = gtk::ColumnViewColumn::builder()
        .title("Modified")
        .factory(&date_factory)
        .sorter(&date_sorter)
        .fixed_width(155)
        .resizable(true)
        .build();
    cv.append_column(&date_col);
    cols.push((date_col, SortKey::Modified));

    cv.sort_by_column(Some(&name_col), gtk::SortType::Ascending);

    (cv, cols)
}

fn build_grid_view(
    selection: &gtk::MultiSelection,
    thumbs: ThumbCache,
    icon_size: Rc<Cell<i32>>,
    item_ctx: ItemCtxHandler,
) -> gtk::GridView {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .halign(gtk::Align::Center)
            .build();
        vbox.add_css_class("grid-tile");
        let icon = gtk::Image::builder().pixel_size(DEFAULT_ICON_SIZE).halign(gtk::Align::Center).build();
        let label = gtk::Label::builder()
            .lines(2)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .justify(gtk::Justification::Center)
            .max_width_chars(15)
            .build();
        vbox.append(&icon);
        vbox.append(&label);
        attach_item_right_click(&vbox, item, item_ctx.clone());
        item.set_child(Some(&vbox));
    });
    let thumbs_grid = thumbs;
    let size_grid = icon_size;
    factory.connect_bind(move |_, obj| {
        let Some(item) = obj.downcast_ref::<gtk::ListItem>() else { return };
        let Some(fitem) = item.item().and_then(|o| o.downcast::<FileItem>().ok()) else { return };
        let Some(vbox) = item.child().and_then(|w| w.downcast::<gtk::Box>().ok()) else { return };
        let px = size_grid.get();
        vbox.set_width_request(px + 44);
        let data = fitem.data();
        if let Some(icon) = vbox.first_child().and_then(|w| w.downcast::<gtk::Image>().ok()) {
            icon.set_pixel_size(px);
            bind_entry_icon(&thumbs_grid, &icon, &data, px);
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
