// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[cfg(target_os = "linux")]
mod dialogs;
#[cfg(target_os = "linux")]
mod inspector;
#[cfg(target_os = "linux")]
mod model;
#[cfg(target_os = "linux")]
mod ops;
#[cfg(target_os = "linux")]
mod pane;
#[cfg(target_os = "linux")]
mod settings;
#[cfg(target_os = "linux")]
mod thumbs;
#[cfg(target_os = "linux")]
mod window;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("RusFiles is only supported on Linux (GTK4 + Libadwaita).");
}

#[cfg(target_os = "linux")]
fn main() -> libadwaita::glib::ExitCode {
    use libadwaita as adw;
    use adw::prelude::*;
    use adw::{gdk, gio, gtk};

    let app = adw::Application::builder()
        .application_id("io.github.thehamix.RusFiles")
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|_| {
        gtk::Window::set_default_icon_name("io.github.thehamix.RusFiles");
        if let Some(display) = gdk::Display::default() {
            let provider = gtk::CssProvider::new();
            provider.load_from_data(include_str!("style.css"));
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        settings::RusSettings::load().apply_theme();
    });

    app.connect_activate(|app| {
        if let Some(win) = app.active_window() {
            win.present();
            return;
        }
        let start = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"));
        let win = window::build_window(app, start);
        win.present();
    });

    app.connect_open(|app, files, _| {
        let start = files
            .first()
            .and_then(|f| f.path())
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/")));
        let win = window::build_window(app, start);
        win.present();
    });

    app.run()
}
