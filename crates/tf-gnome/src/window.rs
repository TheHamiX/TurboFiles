// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use libadwaita as adw;
use adw::prelude::*;
use adw::{gdk, gio, glib, gtk};

use crate::dialogs;
use crate::inspector::InspectorPane;
use crate::model::SortKey;
use crate::model::format_size;
use crate::ops::{self, ClipboardState, Location};
use crate::pane::{FilePane, PaneCallbacks, ViewMode};
use crate::settings::{DEFAULT_ICON_SIZE, RusSettings};
use crate::thumbs::ThumbCache;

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
    thumbs: ThumbCache,
    inspector: InspectorPane,
    settings: Rc<RefCell<RusSettings>>,
    window_title: adw::WindowTitle,
    btn_back: gtk::Button,
    btn_fwd: gtk::Button,
    btn_sidebar: gtk::ToggleButton,
    btn_split: gtk::ToggleButton,
    btn_view: gtk::Button,
    btn_bookmark: gtk::Button,
    btn_inspector: gtk::ToggleButton,
    view_mode: Rc<RefCell<ViewMode>>,
    sort_key: Rc<RefCell<SortKey>>,
    sort_desc: Rc<RefCell<bool>>,
    sidebar_list: gtk::ListBox,
    sidebar_rows: Rc<RefCell<Vec<Location>>>,
    split_view: adw::NavigationSplitView,
    guard_chrome: Rc<Cell<bool>>,
    closed_tabs: Rc<RefCell<Vec<Location>>>,
}

impl WindowState {
    fn active_tab_page(&self) -> Option<adw::TabPage> {
        self.tab_view.selected_page()
    }

    fn active_pane(&self) -> Option<FilePane> {
        let page = self.active_tab_page()?;
        self.tabs.borrow().get(&page).map(TabState::active_pane)
    }

    fn reopen_closed_tab(&self) {
        let loc = self.closed_tabs.borrow_mut().pop();
        if let Some(loc) = loc {
            self.open_tab(loc);
        } else {
            self.toast_overlay.add_toast(adw::Toast::new("No closed tab to reopen"));
        }
    }

    fn sync_chrome(&self) {
        let Some(page) = self.active_tab_page() else { return };
        self.guard_chrome.set(true);

        // Update split active indicator across tabs
        {
            let map = self.tabs.borrow();
            if let Some(ts) = map.get(&page) {
                let has_split = ts.secondary.is_some();
                self.btn_split.set_active(has_split);
                ts.primary.set_active_visual(has_split && !ts.active_secondary);
                if let Some(sec) = &ts.secondary {
                    sec.set_active_visual(ts.active_secondary);
                }
            }
        }

        let mode = *self.view_mode.borrow();
        self.btn_view.set_icon_name(match mode {
            ViewMode::List => "view-grid-symbolic",
            ViewMode::Grid => "view-list-symbolic",
        });

        let pane_opt = self.tabs.borrow().get(&page).map(TabState::active_pane);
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

            let bookmarked = match &loc {
                Location::Dir(d) => self.settings.borrow().is_bookmarked(d),
                _ => false,
            };
            self.btn_bookmark.set_sensitive(matches!(loc, Location::Dir(_)));
            self.btn_bookmark.set_icon_name(if bookmarked {
                "starred-symbolic"
            } else {
                "non-starred-symbolic"
            });

            let sel = pane.selected_entries();
            let first = sel.first().cloned();
            let bytes: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            self.inspector.update_for_selection(first, sel.len(), bytes);

            let selected_index = self.sidebar_rows.borrow().iter().position(|row_loc| row_loc == &loc);
            if let Some(index) = selected_index {
                if let Some(row) = self.sidebar_list.row_at_index(index as i32) {
                    self.sidebar_list.select_row(Some(&row));
                }
            } else {
                self.sidebar_list.unselect_all();
            }
        }
        self.guard_chrome.set(false);
    }

    fn make_pane(&self, page_key: Option<adw::TabPage>, is_secondary: bool, loc: Location) -> FilePane {
        let ws_loc = self.clone();
        let ws_tab = self.clone();
        let ws_focus = self.clone();
        let ws_sel = self.clone();
        let ws_bm = self.clone();
        let icon_size = self.settings.borrow().grid_icon_size;
        let show_hidden = self.settings.borrow().show_hidden;

        let pane = FilePane::new(
            loc,
            self.clipboard.clone(),
            self.thumbs.clone(),
            icon_size,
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
                on_selection_changed: Box::new(move |first, count, bytes| {
                    ws_sel.inspector.update_for_selection(first, count, bytes);
                }),
                on_bookmark_dir: Box::new(move |dir| {
                    ws_bm.toggle_bookmark_path(dir);
                }),
            },
        );
        pane.set_view_mode(*self.view_mode.borrow());
        pane.set_show_hidden(show_hidden);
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
                ts.primary.set_active_visual(false);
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

    fn set_view_mode_all(&self, mode: ViewMode) {
        *self.view_mode.borrow_mut() = mode;
        {
            let mut cfg = self.settings.borrow_mut();
            cfg.view_mode = match mode {
                ViewMode::List => "list".to_string(),
                ViewMode::Grid => "grid".to_string(),
            };
            cfg.save();
        }
        for ts in self.tabs.borrow().values() {
            ts.primary.set_view_mode(mode);
            if let Some(sec) = &ts.secondary {
                sec.set_view_mode(mode);
            }
        }
        self.sync_chrome();
    }

    fn adjust_zoom(&self, delta: i32, reset: bool) {
        let next = if reset {
            DEFAULT_ICON_SIZE
        } else {
            let cur = self
                .active_pane()
                .map(|p| p.grid_icon_size())
                .unwrap_or_else(|| self.settings.borrow().grid_icon_size);
            cur + delta
        };
        self.set_icon_size_all(next);
    }

    fn set_icon_size_all(&self, px: i32) {
        let clamped = px.clamp(48, 144);
        {
            let mut cfg = self.settings.borrow_mut();
            cfg.grid_icon_size = clamped;
            cfg.save();
        }
        for ts in self.tabs.borrow().values() {
            ts.primary.set_grid_icon_size(clamped);
            if let Some(sec) = &ts.secondary {
                sec.set_grid_icon_size(clamped);
            }
        }
    }

    fn open_preferences(&self) {
        let dialog = adw::PreferencesDialog::builder()
            .title("Preferences")
            .build();
        let page = adw::PreferencesPage::new();

        let appearance = adw::PreferencesGroup::builder().title("Appearance").build();

        let theme_row = adw::ComboRow::builder()
            .title("Theme")
            .subtitle("Window colors follow this setting")
            .model(&gtk::StringList::new(&["System Default", "Light", "Dark"]))
            .build();
        theme_row.set_selected(match self.settings.borrow().theme.as_str() {
            "light" => 1,
            "dark" => 2,
            _ => 0,
        });
        let st = self.clone();
        theme_row.connect_selected_notify(move |row| {
            let theme = match row.selected() {
                1 => "light",
                2 => "dark",
                _ => "system",
            };
            let mut cfg = st.settings.borrow_mut();
            cfg.theme = theme.to_string();
            cfg.apply_theme();
            cfg.save();
        });
        appearance.add(&theme_row);

        let view_row = adw::ComboRow::builder()
            .title("Default View")
            .subtitle("List shows details, Grid shows thumbnails")
            .model(&gtk::StringList::new(&["List", "Grid"]))
            .build();
        view_row.set_selected(match *self.view_mode.borrow() {
            ViewMode::List => 0,
            ViewMode::Grid => 1,
        });
        let st = self.clone();
        view_row.connect_selected_notify(move |row| {
            let mode = if row.selected() == 1 { ViewMode::Grid } else { ViewMode::List };
            st.set_view_mode_all(mode);
        });
        appearance.add(&view_row);

        const SIZES: [i32; 4] = [48, 72, 96, 128];
        let cur_size = self.settings.borrow().grid_icon_size;
        let size_idx = SIZES
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| (cur_size - **s).abs())
            .map(|(i, _)| i)
            .unwrap_or(1);
        let size_row = adw::ComboRow::builder()
            .title("Icon Size")
            .model(&gtk::StringList::new(&[
                "Small (48 px)",
                "Medium (72 px)",
                "Large (96 px)",
                "Extra Large (128 px)",
            ]))
            .build();
        size_row.set_selected(size_idx as u32);
        let st = self.clone();
        size_row.connect_selected_notify(move |row| {
            let px = SIZES.get(row.selected() as usize).copied().unwrap_or(DEFAULT_ICON_SIZE);
            st.set_icon_size_all(px);
        });
        appearance.add(&size_row);
        page.add(&appearance);

        let behavior = adw::PreferencesGroup::builder().title("Behavior").build();
        let hidden_row = adw::SwitchRow::builder()
            .title("Show Hidden Files")
            .subtitle("Display files and folders that start with a dot")
            .active(self.settings.borrow().show_hidden)
            .build();
        let st = self.clone();
        hidden_row.connect_active_notify(move |row| {
            let show = row.is_active();
            {
                let mut cfg = st.settings.borrow_mut();
                if cfg.show_hidden == show {
                    return;
                }
                cfg.show_hidden = show;
                cfg.save();
            }
            let panes: Vec<FilePane> = st
                .tabs
                .borrow()
                .values()
                .flat_map(|ts| {
                    let mut v = vec![ts.primary.clone()];
                    if let Some(sec) = &ts.secondary {
                        v.push(sec.clone());
                    }
                    v
                })
                .collect();
            for pane in panes {
                pane.set_show_hidden(show);
            }
        });
        behavior.add(&hidden_row);

        let inspector_row = adw::SwitchRow::builder()
            .title("Live Inspector")
            .subtitle("Show the preview and details sidebar")
            .active(self.settings.borrow().show_inspector)
            .build();
        let st = self.clone();
        inspector_row.connect_active_notify(move |row| {
            let show = row.is_active();
            if st.btn_inspector.is_active() != show {
                st.btn_inspector.set_active(show);
            }
        });
        behavior.add(&inspector_row);
        page.add(&behavior);

        dialog.add(&page);
        dialog.present(Some(&self.window));
    }

    fn toggle_bookmark_path(&self, dir: PathBuf) {
        let added = {
            let mut cfg = self.settings.borrow_mut();
            let res = cfg.toggle_bookmark(dir.clone());
            cfg.save();
            res
        };
        let label = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        let msg = if added {
            format!("Bookmarked \"{label}\"")
        } else {
            format!("Removed \"{label}\" from bookmarks")
        };
        self.toast_overlay.add_toast(adw::Toast::new(&msg));
        self.refresh_sidebar();
        self.sync_chrome();
    }

    fn refresh_sidebar(&self) {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let drives = ops::load_drives();
            let trash_full = ops::trash_item_count().unwrap_or(false);
            let _ = tx.send((drives, trash_full));
        });

        let state = self.clone();
        glib::timeout_add_local(Duration::from_millis(32), move || {
            if let Ok((drives, trash_full)) = rx.try_recv() {
                state.populate_sidebar(drives, trash_full);
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn populate_sidebar(&self, drives: Vec<rf_linux::drives::Drive>, trash_full: bool) {
        while let Some(row) = self.sidebar_list.first_child() {
            self.sidebar_list.remove(&row);
        }
        let mut locs = Vec::new();
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));

        let add_place = |list: &gtk::ListBox, locs: &mut Vec<Location>, label: &str, icon: &str, loc: Location| {
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(10)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(4)
                .margin_end(4)
                .build();
            row_box.add_css_class("sidebar-place");
            let img = gtk::Image::from_icon_name(icon);
            let lbl = gtk::Label::builder().label(label).xalign(0.0).hexpand(true).build();
            row_box.append(&img);
            row_box.append(&lbl);
            list.append(&row_box);
            locs.push(loc);
        };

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
        let trash_icon = if trash_full {
            "user-trash-full-symbolic"
        } else {
            "user-trash-symbolic"
        };
        add_place(&self.sidebar_list, &mut locs, "Trash", trash_icon, Location::Trash);

        // Bookmarks section
        let bookmarks = self.settings.borrow().bookmarks.clone();
        if !bookmarks.is_empty() {
            let hdr = gtk::ListBoxRow::builder().selectable(false).activatable(false).build();
            let sep_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(10)
                .margin_bottom(2)
                .margin_start(8)
                .build();
            sep_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let title = gtk::Label::builder().label("Bookmarks").xalign(0.0).build();
            title.add_css_class("heading");
            title.add_css_class("dim-label");
            title.add_css_class("sidebar-section-title");
            sep_box.append(&title);
            hdr.set_child(Some(&sep_box));
            self.sidebar_list.append(&hdr);
            locs.push(Location::Dir(home.clone()));

            for bm in bookmarks {
                let row_box = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(8)
                    .margin_top(4)
                    .margin_bottom(4)
                    .margin_start(4)
                    .margin_end(2)
                    .build();
                row_box.add_css_class("sidebar-bookmark");
                row_box.append(&gtk::Image::from_icon_name("starred-symbolic"));
                let name = bm
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| bm.display().to_string());
                let lbl = gtk::Label::builder()
                    .label(&name)
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .tooltip_text(&bm.display().to_string())
                    .build();
                let remove_btn = gtk::Button::builder()
                    .icon_name("window-close-symbolic")
                    .tooltip_text("Remove bookmark")
                    .valign(gtk::Align::Center)
                    .build();
                remove_btn.add_css_class("flat");
                remove_btn.add_css_class("circular");
                let ws_rm = self.clone();
                let path_rm = bm.clone();
                remove_btn.connect_clicked(move |_| {
                    ws_rm.toggle_bookmark_path(path_rm.clone());
                });

                row_box.append(&lbl);
                row_box.append(&remove_btn);
                self.sidebar_list.append(&row_box);
                locs.push(Location::Dir(bm));
            }
        }

        // Devices & Mounts section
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
            title.add_css_class("sidebar-section-title");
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
                vbox.add_css_class("sidebar-drive");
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
        self.sync_chrome();
    }
}

pub fn build_window(app: &adw::Application, initial_dir: PathBuf) -> adw::ApplicationWindow {
    let settings = RusSettings::load();
    settings.apply_theme();

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("RusFiles")
        .default_width(settings.window_width)
        .default_height(settings.window_height)
        .build();

    let toast_overlay = adw::ToastOverlay::new();
    window.set_content(Some(&toast_overlay));

    // Sidebar
    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();
    let sidebar_title = adw::WindowTitle::new("RusFiles", "v2.2");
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
    let btn_bookmark = gtk::Button::builder()
        .icon_name("non-starred-symbolic")
        .tooltip_text("Bookmark Folder (Ctrl+D)")
        .build();
    let btn_view = gtk::Button::builder()
        .icon_name(if settings.view_mode == "grid" { "view-list-symbolic" } else { "view-grid-symbolic" })
        .tooltip_text("Switch List / Grid View (Ctrl+1 / Ctrl+2)")
        .build();
    let btn_split = gtk::ToggleButton::builder()
        .icon_name("view-dual-symbolic")
        .tooltip_text("Split View (F3)")
        .build();
    let btn_inspector = gtk::ToggleButton::builder()
        .icon_name("dialog-information-symbolic")
        .active(settings.show_inspector)
        .tooltip_text("Live Inspector (F4)")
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
    content_header.pack_end(&btn_inspector);
    content_header.pack_end(&btn_new_tab);
    content_header.pack_end(&btn_split);
    content_header.pack_end(&btn_view);
    content_header.pack_end(&btn_bookmark);
    content_header.pack_end(&btn_search);

    let tab_view = adw::TabView::new();
    let tab_bar = adw::TabBar::builder()
        .view(&tab_view)
        .autohide(true)
        .build();

    let thumbs = ThumbCache::new();
    let inspector = InspectorPane::new(thumbs.clone(), toast_overlay.clone());
    inspector.set_visible_inspected(settings.show_inspector);

    let main_hbox = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .hexpand(true)
        .vexpand(true)
        .build();
    tab_view.set_hexpand(true);
    tab_view.set_vexpand(true);
    main_hbox.append(&tab_view);
    main_hbox.append(&inspector.root);

    let content_toolbar = adw::ToolbarView::new();
    content_toolbar.add_top_bar(&content_header);
    content_toolbar.add_top_bar(&tab_bar);
    content_toolbar.set_content(Some(&main_hbox));

    let content_page = adw::NavigationPage::builder()
        .title("RusFiles")
        .child(&content_toolbar)
        .build();

    let split_view = adw::NavigationSplitView::builder()
        .sidebar(&sidebar_page)
        .content(&content_page)
        .min_sidebar_width(220.0)
        .max_sidebar_width(295.0)
        .build();

    toast_overlay.set_child(Some(&split_view));

    let initial_view = if settings.view_mode == "grid" {
        ViewMode::Grid
    } else {
        ViewMode::List
    };

    let state = WindowState {
        window: window.clone(),
        toast_overlay,
        tab_view: tab_view.clone(),
        tabs: Rc::new(RefCell::new(HashMap::new())),
        clipboard: Rc::new(RefCell::new(None)),
        thumbs,
        inspector,
        settings: Rc::new(RefCell::new(settings)),
        window_title,
        btn_back: btn_back.clone(),
        btn_fwd: btn_fwd.clone(),
        btn_sidebar: btn_sidebar.clone(),
        btn_split: btn_split.clone(),
        btn_view: btn_view.clone(),
        btn_bookmark: btn_bookmark.clone(),
        btn_inspector: btn_inspector.clone(),
        view_mode: Rc::new(RefCell::new(initial_view)),
        sort_key: Rc::new(RefCell::new(SortKey::Name)),
        sort_desc: Rc::new(RefCell::new(false)),
        sidebar_list: sidebar_list.clone(),
        sidebar_rows: Rc::new(RefCell::new(Vec::new())),
        split_view: split_view.clone(),
        guard_chrome: Rc::new(Cell::new(false)),
        closed_tabs: Rc::new(RefCell::new(Vec::new())),
    };

    state.refresh_sidebar();
    wire_window_signals(
        &state,
        &btn_sidebar,
        &btn_refresh_drives,
        &btn_back,
        &btn_fwd,
        &btn_up,
        &btn_search,
        &btn_bookmark,
        &btn_view,
        &btn_split,
        &btn_inspector,
        &btn_new_tab,
    );
    install_window_actions(&state);
    install_shortcuts(&state);

    let st_close = state.clone();
    window.connect_close_request(move |w| {
        let mut cfg = st_close.settings.borrow_mut();
        cfg.window_width = w.width().max(720);
        cfg.window_height = w.height().max(480);
        cfg.save();
        glib::Propagation::Proceed
    });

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

#[allow(clippy::too_many_arguments)]
fn wire_window_signals(
    state: &WindowState,
    btn_sidebar: &gtk::ToggleButton,
    btn_refresh_drives: &gtk::Button,
    btn_back: &gtk::Button,
    btn_fwd: &gtk::Button,
    btn_up: &gtk::Button,
    btn_search: &gtk::Button,
    btn_bookmark: &gtk::Button,
    btn_view: &gtk::Button,
    btn_split: &gtk::ToggleButton,
    btn_inspector: &gtk::ToggleButton,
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
    btn_bookmark.connect_clicked(move |_| {
        if let Some(p) = st.active_pane() {
            if let Location::Dir(dir) = p.location() {
                st.toggle_bookmark_path(dir);
            }
        }
    });
    let st = state.clone();
    btn_view.connect_clicked(move |_| {
        let next = match *st.view_mode.borrow() {
            ViewMode::List => ViewMode::Grid,
            ViewMode::Grid => ViewMode::List,
        };
        st.set_view_mode_all(next);
    });
    let st = state.clone();
    btn_split.connect_clicked(move |_| {
        if st.guard_chrome.get() {
            return;
        }
        st.toggle_split_view();
    });
    let st = state.clone();
    btn_inspector.connect_toggled(move |b| {
        let show = b.is_active();
        {
            let mut cfg = st.settings.borrow_mut();
            cfg.show_inspector = show;
            cfg.save();
        }
        st.inspector.set_visible_inspected(show);
        if show
            && let Some(pane) = st.active_pane()
        {
            let sel = pane.selected_entries();
            let first = sel.first().cloned();
            let bytes: u64 = sel.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
            st.inspector.update_for_selection(first, sel.len(), bytes);
        }
    });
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
        let mut map = st.tabs.borrow_mut();
        if let Some(ts) = map.remove(page) {
            let mut closed = st.closed_tabs.borrow_mut();
            if closed.len() >= 12 {
                closed.remove(0);
            }
            closed.push(ts.primary.location());
        }
        drop(map);
        glib::Propagation::Proceed
    });
}

fn build_primary_menu() -> gio::Menu {
    let menu = gio::Menu::new();

    let s1 = gio::Menu::new();
    s1.append(Some("New Folder…"), Some("win.new-folder"));
    s1.append(Some("Reopen Closed Tab"), Some("win.reopen-tab"));
    s1.append(Some("New Empty File…"), Some("win.new-file"));
    s1.append(Some("Open in Terminal"), Some("win.open-terminal"));
    menu.append_section(None, &s1);

    let s_view = gio::Menu::new();
    s_view.append(Some("Quick Filter (Ctrl+I)"), Some("win.toggle-filter"));
    s_view.append(Some("Live Inspector (F4)"), Some("win.toggle-inspector"));
    s_view.append(Some("Show Hidden Files (Ctrl+H)"), Some("win.toggle-hidden"));
    s_view.append(Some("Analyze Disk Usage…"), Some("win.disk-usage"));
    menu.append_section(None, &s_view);

    let zoom_menu = gio::Menu::new();
    zoom_menu.append(Some("Zoom In (Ctrl++)"), Some("win.zoom-in"));
    zoom_menu.append(Some("Zoom Out (Ctrl+-)"), Some("win.zoom-out"));
    zoom_menu.append(Some("Reset Zoom (Ctrl+0)"), Some("win.zoom-reset"));
    menu.append_submenu(Some("Icon Size"), &zoom_menu);

    let sort_menu = gio::Menu::new();
    sort_menu.append(Some("Name"), Some("win.sort('name')"));
    sort_menu.append(Some("Type"), Some("win.sort('type')"));
    sort_menu.append(Some("Size"), Some("win.sort('size')"));
    sort_menu.append(Some("Modified"), Some("win.sort('modified')"));
    sort_menu.append(Some("Reverse Order"), Some("win.sort-reverse"));
    menu.append_submenu(Some("Sort By"), &sort_menu);

    let theme_menu = gio::Menu::new();
    theme_menu.append(Some("System Default"), Some("win.theme('system')"));
    theme_menu.append(Some("Light"), Some("win.theme('light')"));
    theme_menu.append(Some("Dark"), Some("win.theme('dark')"));
    menu.append_submenu(Some("Appearance"), &theme_menu);

    let s2 = gio::Menu::new();
    s2.append(Some("Preferences…"), Some("win.preferences"));
    s2.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
    s2.append(Some("About RusFiles"), Some("win.about"));
    menu.append_section(None, &s2);

    menu
}

fn install_window_actions(state: &WindowState) {
    let add_simple = |name: &str, f: Box<dyn Fn()>| {
        let act = gio::SimpleAction::new(name, None);
        act.connect_activate(move |_, _| f());
        state.window.add_action(&act);
    };

    let st = state.clone();
    add_simple("toggle-hidden", Box::new(move || {
        if let Some(p) = st.active_pane() {
            p.toggle_hidden();
            let mut cfg = st.settings.borrow_mut();
            cfg.show_hidden = p.show_hidden();
            cfg.save();
        }
    }));

    let st = state.clone();
    add_simple("toggle-filter", Box::new(move || {
        if let Some(p) = st.active_pane() { p.toggle_filter(); }
    }));

    let st = state.clone();
    add_simple("toggle-inspector", Box::new(move || {
        st.btn_inspector.set_active(!st.btn_inspector.is_active());
    }));

    let st = state.clone();
    add_simple("new-folder", Box::new(move || {
        if let Some(p) = st.active_pane() { p.prompt_new_folder(); }
    }));

    let st = state.clone();
    add_simple("new-file", Box::new(move || {
        if let Some(p) = st.active_pane() { p.prompt_new_file(); }
    }));

    let st = state.clone();
    add_simple("disk-usage", Box::new(move || {
        if let Some(p) = st.active_pane() { p.open_disk_usage(); }
    }));

    let st = state.clone();
    add_simple("open-terminal", Box::new(move || {
        if let Some(p) = st.active_pane() { p.open_terminal(); }
    }));

    let st = state.clone();
    add_simple("zoom-in", Box::new(move || st.adjust_zoom(16, false)));
    let st = state.clone();
    add_simple("zoom-out", Box::new(move || st.adjust_zoom(-16, false)));
    let st = state.clone();
    add_simple("zoom-reset", Box::new(move || st.adjust_zoom(0, true)));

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
    add_simple("sort-reverse", Box::new(move || {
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
    }));

    let st = state.clone();
    let act_theme = gio::SimpleAction::new("theme", Some(glib::VariantTy::STRING));
    act_theme.connect_activate(move |_, param| {
        let Some(theme_str) = param.and_then(|v| v.str()) else { return };
        let mut cfg = st.settings.borrow_mut();
        cfg.theme = theme_str.to_string();
        cfg.normalize();
        cfg.apply_theme();
        cfg.save();
    });
    state.window.add_action(&act_theme);

    let st = state.clone();
    add_simple("preferences", Box::new(move || {
        st.open_preferences();
    }));

    let st = state.clone();
    add_simple("reopen-tab", Box::new(move || {
        st.reopen_closed_tab();
    }));

    let win_sc = state.window.clone();
    add_simple("shortcuts", Box::new(move || {
        dialogs::show_shortcuts_dialog(&win_sc);
    }));

    let win_about = state.window.clone();
    add_simple("about", Box::new(move || {
        dialogs::show_about(&win_about);
    }));
}

fn install_shortcuts(state: &WindowState) {
    let ctrl = gtk::EventControllerKey::new();
    ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
    let st = state.clone();
    ctrl.connect_key_pressed(move |_, key, _, mods| {
        let is_ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let is_alt = mods.contains(gdk::ModifierType::ALT_MASK);
        let is_shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        let focus_w = gtk::prelude::GtkWindowExt::focus(&st.window);
        let typing = focus_w.as_ref().is_some_and(|w| {
            w.is::<gtk::Entry>()
                || w.is::<gtk::SearchEntry>()
                || w.is::<gtk::SpinButton>()
                || w.is::<gtk::PasswordEntry>()
                || w.is::<gtk::Text>()
                || w.is::<gtk::TextView>()
        });
        let on_button = focus_w
            .as_ref()
            .is_some_and(|w| w.is::<gtk::Button>() || w.is::<gtk::ToggleButton>());

        if typing {
            return glib::Propagation::Proceed;
        }

        if is_ctrl && is_shift && (key == gdk::Key::t || key == gdk::Key::T) {
            st.reopen_closed_tab();
            return glib::Propagation::Stop;
        }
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
        if is_ctrl && key == gdk::Key::i {
            if let Some(p) = st.active_pane() { p.toggle_filter(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::comma {
            st.open_preferences();
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::h {
            if let Some(p) = st.active_pane() {
                p.toggle_hidden();
                let mut cfg = st.settings.borrow_mut();
                cfg.show_hidden = p.show_hidden();
                cfg.save();
            }
            return glib::Propagation::Stop;
        }
        if is_ctrl && (key == gdk::Key::d || key == gdk::Key::D) {
            if is_shift {
                if let Some(p) = st.active_pane() { p.duplicate_selected(); }
            } else if let Some(p) = st.active_pane() {
                p.bookmark_current_or_selected();
            }
            return glib::Propagation::Stop;
        }
        if is_ctrl && (key == gdk::Key::plus || key == gdk::Key::equal || key == gdk::Key::KP_Add) {
            st.adjust_zoom(16, false);
            return glib::Propagation::Stop;
        }
        if is_ctrl && (key == gdk::Key::minus || key == gdk::Key::KP_Subtract) {
            st.adjust_zoom(-16, false);
            return glib::Propagation::Stop;
        }
        if is_ctrl && (key == gdk::Key::_0 || key == gdk::Key::KP_0) {
            st.adjust_zoom(0, true);
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::_1 {
            st.set_view_mode_all(ViewMode::List);
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::_2 {
            st.set_view_mode_all(ViewMode::Grid);
            return glib::Propagation::Stop;
        }
        if is_ctrl && (key == gdk::Key::question || key == gdk::Key::slash) {
            dialogs::show_shortcuts_dialog(&st.window);
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F1 {
            dialogs::show_shortcuts_dialog(&st.window);
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F3 {
            st.toggle_split_view();
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::F4 {
            st.btn_inspector.set_active(!st.btn_inspector.is_active());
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
        if is_ctrl && is_alt && key == gdk::Key::n {
            if let Some(p) = st.active_pane() { p.prompt_new_file(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::m {
            if let Some(p) = st.active_pane() { p.prompt_bulk_rename(); }
            return glib::Propagation::Stop;
        }
        if is_alt && key == gdk::Key::Return {
            if let Some(p) = st.active_pane() { p.open_properties(); }
            return glib::Propagation::Stop;
        }

        if key == gdk::Key::space && !is_ctrl && !is_alt && !on_button {
            if let Some(p) = st.active_pane() { p.quick_look(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && is_shift && (key == gdk::Key::C || key == gdk::Key::c) {
            if let Some(p) = st.active_pane() { p.copy_path_to_clipboard(); }
            return glib::Propagation::Stop;
        }
        if is_ctrl && key == gdk::Key::a {
            if let Some(p) = st.active_pane() { p.select_all(); }
            return glib::Propagation::Stop;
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
        if is_ctrl && key == gdk::Key::z {
            if let Some(p) = st.active_pane() { p.undo(); }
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
