// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};

use crate::dialogs;
use crate::model::{SortKey, format_size};
use crate::ops::{self, ClipboardState, Location};
use crate::pane::{FilePane, PaneCallbacks, ViewMode};

#[derive(Clone)]
struct TabState {
    container: gtk::Box,
    primary: FilePane,
    secondary: Option<FilePane>,
    active_secondary: bool,
}

impl TabState {
    fn active_pane(&self) -> FilePane {
        if self.active_secondary
            && let Some(sec) = &self.secondary
        {
            return sec.clone();
        }
        self.primary.clone()
    }
}

#[derive(Clone)]
struct WindowState {
    window: adw::ApplicationWindow,
    toast_overlay: adw::ToastOverlay,
    tab_view: adw::TabView,
    tabs: Rc<RefCell<HashMap<adw::TabPage, TabState>>>,
    clipboard: ClipboardState,
    window_title: adw::WindowTitle,
    btn_back: gtk::Button,
    btn_fwd: gtk::Button,
    btn_sidebar: gtk::ToggleButton,
    btn_split: gtk::ToggleButton,
    btn_view: gtk::Button,
    view_mode: Rc<RefCell<ViewMode>>,
    sort_key: Rc<RefCell<SortKey>>,
    sort_desc: Rc<RefCell<bool>>,
    sidebar_list: gtk::ListBox,
    sidebar_rows: Rc<RefCell<Vec<Location>>>,
    split_view: adw::NavigationSplitView,
}

impl WindowState {
    fn active_tab_page(&self) -> Option<adw::TabPage> {
        self.tab_view.selected_page()
    }

    fn active_pane(&self) -> Option<FilePane> {
        let page = self.active_tab_page()?;
        self.tabs.borrow().get(&page).map(TabState::active_pane)
    }

    fn sync_chrome(&self) {
        let Some(page) = self.active_tab_page() else { return };
        let pane_opt = self.tabs.borrow().get(&page).map(TabState::active_pane);
        let has_split = self.tabs.borrow().get(&page).is_some_and(|t| t.secondary.is_some());
        self.btn_split.set_active(has_split);

        if let Some(pane) = pane_opt {
            let loc = pane.location();
            let title = loc.title();
            let sub = loc.address_text();
            page.set_title(&title);
            self.window_title.set_title(&title);
            self.window_title.set_subtitle(&sub);
            self.window.set_title(Some(&format!("{title} — RusFiles")));
            self.btn_back.set_sensitive(pane.can_go_back());
            self.btn_fwd.set_sensitive(pane.can_go_forward());
        }
    }

    fn make_pane(&self, page_key: Option<adw::TabPage>, is_secondary: bool, loc: Location) -> FilePane {
        let ws_loc = self.clone();
        let ws_tab = self.clone();
        let ws_focus = self.clone();
        let pane = FilePane::new(
            loc,
            self.clipboard.clone(),
            self.window.clone(),
            self.toast_overlay.clone(),
            PaneCallbacks {
                on_location_changed: Box::new(move |_| {
                    ws_loc.sync_chrome();
                }),
                on_open_new_tab: Box::new(move |new_loc| {
                    ws_tab.open_tab(new_loc);
                }),
                on_focus: Box::new(move || {
                    if let Some(p) = &page_key
                        && let Some(ts) = ws_focus.tabs.borrow_mut().get_mut(p)
                    {
                        ts.active_secondary = is_secondary;
                    }
                    ws_focus.sync_chrome();
                }),
            },
        );
        pane.set_view_mode(*self.view_mode.borrow());
        pane.set_sort(*self.sort_key.borrow(), *self.sort_desc.borrow());
        pane
    }

    fn open_tab(&self, loc: Location) {
        let container = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();
        let page = self.tab_view.append(&container);
        page.set_title(&loc.title());

        let primary = self.make_pane(Some(page.clone()), false, loc);
        container.append(&primary.root);

        self.tabs.borrow_mut().insert(
            page.clone(),
            TabState {
                container,
                primary,
                secondary: None,
                active_secondary: false,
            },
        );
        self.tab_view.set_selected_page(&page);
        self.sync_chrome();
    }

    fn toggle_split_view(&self) {
        let Some(page) = self.active_tab_page() else { return };
        let has_secondary = self.tabs.borrow().get(&page).is_some_and(|t| t.secondary.is_some());

        if has_secondary {
            let mut map = self.tabs.borrow_mut();
            if let Some(ts) = map.get_mut(&page) {
                while let Some(child) = ts.container.first_child() {
                    ts.container.remove(&child);
                }
                ts.secondary = None;
                ts.active_secondary = false;
                ts.container.append(&ts.primary.root);
            }
            drop(map);
            self.sync_chrome();
            return;
        }

        let current_loc = self
            .tabs
            .borrow()
            .get(&page)
            .map(|t| t.primary.location())
            .unwrap_or_else(|| Location::Dir(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))));
        let sec = self.make_pane(Some(page.clone()), true, current_loc);

        let mut map = self.tabs.borrow_mut();
        if let Some(ts) = map.get_mut(&page) {
            while let Some(child) = ts.container.first_child() {
                ts.container.remove(&child);
            }
            let paned = gtk::Paned::builder()
                .orientation(gtk::Orientation::Horizontal)
                .wide_handle(true)
                .hexpand(true)
                .vexpand(true)
                .start_child(&ts.primary.root)
                .end_child(&sec.root)
                .build();
            ts.container.append(&paned);
            ts.secondary = Some(sec);
            ts.active_secondary = true;
        }
        drop(map);
        self.sync_chrome();
    }

    fn refresh_sidebar(&self) {
        while let Some(row) = self.sidebar_list.first_child() {
            self.sidebar_list.remove(&row);
        }
        let mut locs = Vec::new();

        let add_place = |list: &gtk::ListBox, locs: &mut Vec<Location>, label: &str, icon: &str, loc: Location| {
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(10)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(4)
                .margin_end(4)
                .build();
            let img = gtk::Image::from_icon_name(icon);
            let lbl = gtk::Label::builder().label(label).xalign(0.0).hexpand(true).build();
            row_box.append(&img);
            row_box.append(&lbl);
            list.append(&row_box);
            locs.push(loc);
        };

        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        add_place(&self.sidebar_list, &mut locs, "Home", "user-home-symbolic", Location::Dir(home.clone()));
        if let Some(p) = dirs::desktop_dir().filter(|p| p.exists()) {
            add_place(&self.sidebar_list, &mut locs, "Desktop", "user-desktop-symbolic", Location::Dir(p));
        }
        if let Some(p) = dirs::document_dir().filter(|p| p.exists()) {
            add_place(&self.sidebar_list, &mut locs, "Documents", "folder-documents-symbolic", Location::Dir(p));
        }
        if let Some(p) = dirs::download_dir().filter(|p| p.exists()) {
            add_place(&self.sidebar_list, &mut locs, "Downloads", "folder-download-symbolic", Location::Dir(p));
        }
        if let Some(p) = dirs::audio_dir().filter(|p| p.exists()) {
            add_place(&self.sidebar_list, &mut locs, "Music", "folder-music-symbolic", Location::Dir(p));
        }
        if let Some(p) = dirs::picture_dir().filter(|p| p.exists()) {
            add_place(&self.sidebar_list, &mut locs, "Pictures", "folder-pictures-symbolic", Location::Dir(p));
        }
        if let Some(p) = dirs::video_dir().filter(|p| p.exists()) {
            add_place(&self.sidebar_list, &mut locs, "Videos", "folder-videos-symbolic", Location::Dir(p));
        }
        let trash_icon = if ops::trash_item_count().unwrap_or(false) {
            "user-trash-full-symbolic"
        } else {
            "user-trash-symbolic"
        };
        add_place(&self.sidebar_list, &mut locs, "Trash", trash_icon, Location::Trash);

        let drives = ops::load_drives();
        if !drives.is_empty() {
            let hdr = gtk::ListBoxRow::builder().selectable(false).activatable(false).build();
            let sep_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(10)
                .margin_bottom(2)
                .margin_start(8)
                .build();
            sep_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let title = gtk::Label::builder().label("Devices & Mounts").xalign(0.0).build();
            title.add_css_class("heading");
            title.add_css_class("dim-label");
            sep_box.append(&title);
            hdr.set_child(Some(&sep_box));
            self.sidebar_list.append(&hdr);
            locs.push(Location::Dir(home));

            for d in drives {
                let icon = if d.external || d.kind == rf_linux::drives::DriveKind::Removable {
                    "drive-removable-media-symbolic"
                } else {
                    "drive-harddisk-symbolic"
                };
                let vbox = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(3)
                    .margin_top(5)
                    .margin_bottom(5)
                    .margin_start(4)
                    .margin_end(4)
                    .build();
                let top = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).spacing(10).build();
                top.append(&gtk::Image::from_icon_name(icon));
                let name_lbl = gtk::Label::builder()
                    .label(&d.display_name())
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                top.append(&name_lbl);
                if d.total > 0 {
                    let free_lbl = gtk::Label::builder().label(&format!("{} free", format_size(d.free))).build();
                    free_lbl.add_css_class("caption");
                    free_lbl.add_css_class("dim-label");
                    top.append(&free_lbl);
                }
                vbox.append(&top);
                if d.total > 0 {
                    let bar = gtk::LevelBar::builder()
                        .min_value(0.0)
                        .max_value(1.0)
                        .value(d.used_fraction() as f64)
                        .build();
                    vbox.append(&bar);
                }
                self.sidebar_list.append(&vbox);
                locs.push(Location::Dir(d.root));
            }
        }

        *self.sidebar_rows.borrow_mut() = locs;
    }
}

pub fn build_window(app: &adw::Application, initial_dir: PathBuf) -> adw::ApplicationWindow {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("RusFiles")
        .default_width(1180)
        .default_height(760)
        .build();

    let toast_overlay = adw::ToastOverlay::new();
    window.set_content(Some(&toast_overlay));

    // Sidebar
    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();
    let sidebar_title = adw::WindowTitle::new("RusFiles", "");
    sidebar_header.set_title_widget(Some(&sidebar_title));
    let btn_refresh_drives = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Refresh devices")
        .build();
    sidebar_header.pack_end(&btn_refresh_drives);
    sidebar_toolbar.add_top_bar(&sidebar_header);

    let sidebar_list = gtk::ListBox::new();
    sidebar_list.add_css_class("navigation-sidebar");
    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&sidebar_list)
        .build();
    sidebar_toolbar.set_content(Some(&sidebar_scroll));

    let sidebar_page = adw::NavigationPage::builder()
        .title("Places")
        .child(&sidebar_toolbar)
        .build();

    // Content HeaderBar
    let content_header = adw::HeaderBar::new();
    let btn_sidebar = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-symbolic")
        .active(true)
        .tooltip_text("Toggle Sidebar (F9)")
        .build();
    let btn_back = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text("Back (Alt+Left)")
        .build();
    let btn_fwd = gtk::Button::builder()
        .icon_name("go-next-symbolic")
        .tooltip_text("Forward (Alt+Right)")
        .build();
    let btn_up = gtk::Button::builder()
        .icon_name("go-up-symbolic")
        .tooltip_text("Parent Folder (Alt+Up)")
        .build();

    let nav_box = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).build();
    nav_box.add_css_class("linked");
    nav_box.append(&btn_back);
    nav_box.append(&btn_fwd);
    nav_box.append(&btn_up);

    content_header.pack_start(&btn_sidebar);
    content_header.pack_start(&nav_box);

    let window_title = adw::WindowTitle::new("RusFiles", "");
    content_header.set_title_widget(Some(&window_title));

    let btn_search = gtk::Button::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Search Folder (Ctrl+F)")
        .build();
    let btn_view = gtk::Button::builder()
        .icon_name("view-grid-symbolic")
        .tooltip_text("Switch List / Grid View")
        .build();
    let btn_split = gtk::ToggleButton::builder()
        .icon_name("view-dual-symbolic")
        .tooltip_text("Split View (F3)")
        .build();
    let btn_new_tab = gtk::Button::builder()
        .icon_name("tab-new-symbolic")
        .tooltip_text("New Tab (Ctrl+T)")
        .build();

    let primary_menu = build_primary_menu();
    let btn_menu = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&primary_menu)
        .tooltip_text("Main Menu")
        .build();

    content_header.pack_end(&btn_menu);
    content_header.pack_end(&btn_new_tab);
    content_header.pack_end(&btn_split);
    content_header.pack_end(&btn_view);
    content_header.pack_end(&btn_search);

    let tab_view = adw::TabView::new();
    let tab_bar = adw::TabBar::builder()
        .view(&tab_view)
        .autohide(true)
        .build();

    let content_toolbar = adw::ToolbarView::new();
    content_toolbar.add_top_bar(&content_header);
    content_toolbar.add_top_bar(&tab_bar);
    content_toolbar.set_content(Some(&tab_view));

    let content_page = adw::NavigationPage::builder()
        .title("RusFiles")
        .child(&content_toolbar)
        .build();

    let split_view = adw::NavigationSplitView::builder()
        .sidebar(&sidebar_page)
        .content(&content_page)
        .min_sidebar_width(210.0)
        .max_sidebar_width(280.0)
        .build();

    toast_overlay.set_child(Some(&split_view));

    let state = WindowState {
        window: window.clone(),
        toast_overlay,
        tab_view: tab_view.clone(),
        tabs: Rc::new(RefCell::new(HashMap::new())),
        clipboard: Rc::new(RefCell::new(None)),
        window_title,
        btn_back: btn_back.clone(),
        btn_fwd: btn_fwd.clone(),
        btn_sidebar: btn_sidebar.clone(),
        btn_split: btn_split.clone(),
        btn_view: btn_view.clone(),
        view_mode: Rc::new(RefCell::new(ViewMode::List)),
        sort_key: Rc::new(RefCell::new(SortKey::Name)),
        sort_desc: Rc::new(RefCell::new(false)),
        sidebar_list: sidebar_list.clone(),
        sidebar_rows: Rc::new(RefCell::new(Vec::new())),
        split_view: split_view.clone(),
    };

    state.refresh_sidebar();
    wire_window_signals(&state, &btn_sidebar, &btn_refresh_drives, &btn_back, &btn_fwd, &btn_up, &btn_search, &btn_view, &btn_split, &btn_new_tab);
    install_window_actions(&state);
    install_shortcuts(&state);

    let start_loc = if initial_dir.is_dir() {
        Location::Dir(initial_dir)
    } else if initial_dir.is_file() && rf_archive::is_supported(&initial_dir) {
        Location::Archive { file: initial_dir, inner: String::new() }
    } else {
        Location::Dir(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")))
    };
    state.open_tab(start_loc);

    window
}

fn wire_window_signals(
    state: &WindowState,
    btn_sidebar: &gtk::ToggleButton,
    btn_refresh_drives: &gtk::Button,
    btn_back: &gtk::Button,
    btn_fwd: &gtk::Button,
    btn_up: &gtk::Button,
    btn_search: &gtk::Button,
    btn_view: &gtk::Button,
    btn_split: &gtk::ToggleButton,
    btn_new_tab: &gtk::Button,
) {
    let sv = state.split_view.clone();
    btn_sidebar.connect_toggled(move |b| {
        let show = b.is_active();
        sv.set_collapsed(!show);
        if !show {
            sv.set_show_content(true);
        }
    });

    let st = state.clone();
    btn_refresh_drives.connect_clicked(move |_| st.refresh_sidebar());

    let st = state.clone();
    state.sidebar_list.connect_row_activated(move |_, row| {
        let idx = row.index();
        if idx < 0 {
            return;
        }
        let target = st.sidebar_rows.borrow().get(idx as usize).cloned();
        if let Some(loc) = target
            && let Some(pane) = st.active_pane()
        {
            pane.navigate(loc);
        }
    });

    let st = state.clone();
    btn_back.connect_clicked(move |_| {
        if let Some(p) = st.active_pane() { p.go_back(); }
    });
    let st = state.clone();
    btn_fwd.connect_clicked(move |_| {
        if let Some(p) = st.active_pane() { p.go_forward(); }
    });
    let st = state.clone();
    btn_up.connect_clicked(move |_| {
        if let Some(p) = st.active_pane() { p.go_up(); }
    });
    let st = state.clone();
    btn_search.connect_clicked(move |_| {
        if let Some(p) = st.active_pane() { p.toggle_search(); }
    });
    let st = state.clone();
    btn_view.connect_clicked(move |b| {
        let next = {
            let mut m = st.view_mode.borrow_mut();
            *m = match *m {
                ViewMode::List => ViewMode::Grid,
                ViewMode::Grid => ViewMode::List,
            };
            *m
        };
        b.set_icon_name(match next {
            ViewMode::List => "view-grid-symbolic",
            ViewMode::Grid => "view-list-symbolic",
        });
        for ts in st.tabs.borrow().values() {
            ts.primary.set_view_mode(next);
            if let Some(sec) = &ts.secondary {
                sec.set_view_mode(next);
            }
        }
    });
    let st = state.clone();
    btn_split.connect_clicked(move |_| st.toggle_split_view());
    let st = state.clone();
    btn_new_tab.connect_clicked(move |_| {
        let loc = st
            .active_pane()
            .map(|p| p.location())
            .unwrap_or_else(|| Location::Dir(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))));
        st.open_tab(loc);
    });

    let st = state.clone();
    state.tab_view.connect_selected_page_notify(move |_| st.sync_chrome());

    let st = state.clone();
    state.tab_view.connect_close_page(move |tv, page| {
        if tv.n_pages() <= 1 {
            return glib::Propagation::Stop;
        }
        st.tabs.borrow_mut().remove(page);
        glib::Propagation::Proceed
    });
}

fn build_primary_menu() -> gio::Menu {
    let menu = gio::Menu::new();

    let s1 = gio::Menu::new();
    s1.append(Some("New Folder…"), Some("win.new-folder"));
    s1.append(Some("Open in Terminal"), Some("win.open-terminal"));
    s1.append(Some("Show Hidden Files"), Some("win.toggle-hidden"));
    menu.append_section(None, &s1);

    let sort_menu = gio::Menu::new();
    sort_menu.append(Some("Name"), Some("win.sort('name')"));
    sort_menu.append(Some("Size"), Some("win.sort('size')"));
    sort_menu.append(Some("Modified"), Some("win.sort('modified')"));
    sort_menu.append(Some("Type"), Some("win.sort('type')"));
    sort_menu.append(Some("Reverse Order"), Some("win.sort-reverse"));
    menu.append_submenu(Some("Sort By"), &sort_menu);

    let s2 = gio::Menu::new();
    s2.append(Some("About RusFiles"), Some("win.about"));
    menu.append_section(None, &s2);

    menu
}

fn install_window_actions(state: &WindowState) {
    let st = state.clone();
    let act_hidden = gio::SimpleAction::new("toggle-hidden", None);
    act_hidden.connect_activate(move |_, _| {
        if let Some(p) = st.active_pane() { p.toggle_hidden(); }
    });
    state.window.add_action(&act_hidden);

    let st = state.clone();
    let act_nf = gio::SimpleAction::new("new-folder", None);
    act_nf.connect_activate(move |_, _| {
        if let Some(p) = st.active_pane() { p.prompt_new_folder(); }
    });
    state.window.add_action(&act_nf);

    let st = state.clone();
    let act_term = gio::SimpleAction::new("open-terminal", None);
    act_term.connect_activate(move |_, _| {
        if let Some(p) = st.active_pane() { p.open_terminal(); }
    });
    state.window.add_action(&act_term);

    let st = state.clone();
    let act_sort = gio::SimpleAction::new("sort", Some(glib::VariantTy::STRING));
    act_sort.connect_activate(move |_, param| {
        let Some(key_str) = param.and_then(|v| v.str()) else { return };
        let key = match key_str {
            "size" => SortKey::Size,
            "modified" => SortKey::Modified,
            "type" => SortKey::Type,
            _ => SortKey::Name,
        };
        *st.sort_key.borrow_mut() = key;
        let desc = *st.sort_desc.borrow();
        for ts in st.tabs.borrow().values() {
            ts.primary.set_sort(key, desc);
            if let Some(sec) = &ts.secondary {
                sec.set_sort(key, desc);
            }
        }
    });
    state.window.add_action(&act_sort);

    let st = state.clone();
    let act_rev = gio::SimpleAction::new("sort-reverse", None);
    act_rev.connect_activate(move |_, _| {
        let desc = {
            let mut d = st.sort_desc.borrow_mut();
            *d = !*d;
            *d
        };
        let key = *st.sort_key.borrow();
        for ts in st.tabs.borrow().values() {
            ts.primary.set_sort(key, desc);
            if let Some(sec) = &ts.secondary {
                sec.set_sort(key, desc);
            }
        }
    });
    state.window.add_action(&act_rev);

    let win_about = state.window.clone();
    let act_about = gio::SimpleAction::new("about", None);
    act_about.connect_activate(move |_, _| {
        dialogs::show_about(&win_about);
    });
    state.window.add_action(&act_about);
}

fn install_shortcuts(state: &WindowState) {
    let ctrl = gtk::EventControllerKey::new();
    ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
    let st = state.clone();
    ctrl.connect_key_pressed(move |_, key, _, mods| {
        let is_ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let is_alt = mods.contains(gdk::ModifierType::ALT_MASK);
        let is_shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let typing = gtk::prelude::GtkWindowExt::focus(&st.window).is_some_and(|w| w.is::<gtk::Text>());

        if is_ctrl && key == gdk::Key::t {
            let loc = st
                .active_pane()
                .map(|p| p.location())
                .unwrap_or_else(|| Location::Dir(dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))));
            st.open_tab(loc);
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::w {
            if let Some(page) = st.active_tab_page()
                && st.tab_view.n_pages() > 1
            {
                st.tab_view.close_page(&page);
            }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::l {
            if let Some(p) = st.active_pane() { p.focus_path_entry(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::f {
            if let Some(p) = st.active_pane() { p.toggle_search(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::h {
            if let Some(p) = st.active_pane() { p.toggle_hidden(); }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F3 {
            st.toggle_split_view();
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F9 {
            st.btn_sidebar.set_active(!st.btn_sidebar.is_active());
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F5 || (is_ctrl && key == gdk::Key::r) {
            if let Some(p) = st.active_pane() { p.refresh(); }
            return glib::Propagation::Stop;
        }
        if is_alt && key == gdk::Key::Left {
            if let Some(p) = st.active_pane() { p.go_back(); }
            return glib::Propagation::Stop;
        }
        if is_alt && key == gdk::Key::Right {
            if let Some(p) = st.active_pane() { p.go_forward(); }
            return glib::Propagation::Stop;
        }
        if is_alt && key == gdk::Key::Up {
            if let Some(p) = st.active_pane() { p.go_up(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && is_shift && (key == gdk::Key::N || key == gdk::Key::n) {
            if let Some(p) = st.active_pane() { p.prompt_new_folder(); }
            return glib::Propagation::Stop;
        }
        if is_alt && key == gdk::Key::Return {
            if let Some(p) = st.active_pane() { p.open_properties(); }
            return glib::Propagation::Stop;
        }

        if typing {
            return glib::Propagation::Proceed;
        }

        if is_ctrl && key == gdk::Key::c {
            if let Some(p) = st.active_pane() { p.copy_selected(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::x {
            if let Some(p) = st.active_pane() { p.cut_selected(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::v {
            if let Some(p) = st.active_pane() { p.paste_here(); }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F2 {
            if let Some(p) = st.active_pane() { p.prompt_rename(); }
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::Delete {
            if let Some(p) = st.active_pane() { p.delete_selected(is_shift); }
            return glib::Propagation::Stop;
        }

        glib::Propagation::Proceed
    });
    state.window.add_controller(ctrl);
}
