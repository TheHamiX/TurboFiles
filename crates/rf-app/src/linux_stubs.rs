// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

//! Minimal no-op stubs for Windows-only OS-replacement subsystems (`dock`, `shell`, `snip`,
//! `admin_helper`, `installer`, `cursor_blur`) on non-Windows targets.
#![allow(dead_code, unused_variables, unused_imports)]

pub mod dock_api {
    use gpui_kit::App;

    pub const ARG: &str = "--dock";

    pub mod host {
        pub struct Host;
        impl gpui_kit::Global for Host {}
    }

    pub fn acquire() -> Option<(rf_win::single_instance::InstanceGuard, futures::channel::mpsc::UnboundedReceiver<String>)> {
        None
    }

    pub fn run(_messages: Option<futures::channel::mpsc::UnboundedReceiver<String>>, _cx: &mut App) {}

    pub fn restart_requested() -> bool {
        false
    }

    pub mod control {
        use crate::settings::Settings;

        pub const APP: &str = "rustyfiles-dock";

        pub fn is_running() -> bool {
            false
        }
        pub fn may_send_size() -> bool {
            false
        }
        pub fn stop_now() -> bool {
            false
        }
        pub fn stop_for_update() {}
        pub fn start_if_wanted(_s: &Settings) {}
        pub fn start_early(_s: &Settings) -> bool {
            false
        }
        pub fn sync_process(_s: &Settings) {}

        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct MenuSettings;
        impl MenuSettings {
            pub fn decode(_msg: &str) -> Option<Self> {
                None
            }
            pub fn of(_s: &Settings) -> Self {
                Self
            }
            pub fn apply(self, _s: &mut Settings) {}
        }
    }

    pub mod actions {
        use std::path::Path;

        pub fn show_in_folder_args(path: &Path) -> Vec<String> {
            vec![path.display().to_string()]
        }
        pub fn run_rustyfiles(_args: Vec<String>) {}
    }

    pub mod look {
        use crate::theme::Palette;

        pub fn plain() -> bool {
            true
        }
        pub fn popup_no_glass() -> bool {
            true
        }
        pub fn follows_app_theme() -> bool {
            false
        }
        pub fn app_theme(system_dark: bool) -> Palette {
            if system_dark { Palette::dark() } else { Palette::light() }
        }
        pub fn solid_bar_rgb(_p: &Palette) -> (u32, u32) {
            (0x1C1C1E, 0x2C2C2E)
        }
    }

    pub mod size_slider {
        use gpui_kit::{AnyElement, App, IntoElement, div};
        use crate::settings::Settings;
        use crate::theme::Palette;

        pub(crate) fn control(_p: &Palette, _s: &Settings, _cx: &mut App) -> AnyElement {
            div().into_any_element()
        }
    }

    pub mod side_card {
        use gpui_kit::{AnyElement, App, IntoElement, div};
        use crate::settings::Settings;
        use crate::theme::Palette;

        pub(crate) fn card(_p: &Palette, _s: &Settings, _cx: &mut App) -> AnyElement {
            div().into_any_element()
        }
    }

    pub mod weather_card {
        use gpui_kit::AnyElement;
        use crate::settings::Settings;
        use crate::theme::Palette;

        pub(crate) fn cards(_p: &Palette, _s: &Settings) -> Vec<AnyElement> {
            Vec::new()
        }
    }

    pub mod cc_card {
        use gpui_kit::{Div, div};
        use crate::settings::Settings;
        use crate::theme::Palette;

        pub(crate) fn card(_p: &Palette, _s: &Settings, _live: bool) -> Div {
            div()
        }
    }

    pub mod status_card {
        use gpui_kit::{Div, div};
        use crate::settings::Settings;
        use crate::theme::Palette;

        pub(crate) fn card(_p: &Palette, _s: &Settings, _live: bool) -> Div {
            div()
        }
    }
}

pub mod desktop_api {
    use gpui_kit::App;

    pub mod args {
        pub const ARG: &str = "--desktop-preview";
        pub const ENV_DIR: &str = "RUSTYFILES_DESKTOP_DIR";
        pub struct PreviewArgs;
        pub fn parse(_args: &[String], _env: Option<&str>) -> PreviewArgs {
            PreviewArgs
        }
    }

    pub mod open {
        pub fn mark(_msg: &str) {}
    }

    pub fn window_open(_cx: &App) -> bool {
        false
    }
    pub fn open_preview(_args: args::PreviewArgs, _cx: &mut App) {}
}

pub mod shell_api {
    pub const ARG: &str = "--shell";

    pub fn is_host_arg(first: Option<&str>) -> bool {
        matches!(first, Some(crate::dock::ARG) | Some(ARG))
    }

    pub fn note_host_start(_args: &[String]) {}

    pub mod cover {
        use gpui_kit::{App, WindowId};

        pub fn window_ids(_cx: &App) -> Vec<WindowId> {
            Vec::new()
        }
        pub fn recover_explorer_icons() {}
    }

    pub mod exits {
        #[derive(Clone, Copy, Debug)]
        pub enum Exit {
            AnotherHost,
        }
        pub fn on_panic(_info: &std::panic::PanicHookInfo<'_>) {}
        pub fn log_exit(_why: Exit, _detail: &str) {}
        pub fn after_run() {}
    }

    pub mod keylayer {
        use gpui_kit::App;
        pub fn watch_main(_cx: &mut App) {}
    }

    pub mod lost_guard {
        pub fn restart_if_lost() {}
    }

    pub mod probe {
        pub const ARG: &str = "--shell-probe";
        pub fn run() -> i32 {
            0
        }
    }

    pub mod switcher {
        use gpui_kit::App;
        pub const ARG: &str = "--switcher-preview";
        pub fn open_preview(_cx: &mut App) -> bool {
            false
        }
    }

    pub mod timing {
        pub fn mark(_label: &str) {}
    }

    pub mod taskbar_hide {
        use gpui_kit::App;
        pub fn fault(_cx: &App) -> Option<rf_win::taskbar_hide::Fault> {
            None
        }
    }
}

pub mod snip {
    use gpui_kit::{AnyElement, App};
    use crate::settings::Settings;
    use crate::theme::Palette;

    pub fn is_arg(first: Option<&str>) -> bool {
        first == Some("--snip")
    }
    pub fn active(_cx: &App) -> bool {
        false
    }
    pub fn run_standalone(_cx: &mut App) {}
    pub fn settings_cards(_p: &Palette, _s: &Settings) -> Vec<AnyElement> {
        Vec::new()
    }
}

pub mod admin_helper {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use gpui_kit::{App, SharedString};

    pub const OFFERED: bool = false;
    pub static ON: AtomicBool = AtomicBool::new(false);
    pub static WOULD_HELP: AtomicBool = AtomicBool::new(false);
    pub static OUTDATED: AtomicBool = AtomicBool::new(false);

    pub fn check_version() {}
    pub fn refresh_state() {}
    pub fn note() -> Option<SharedString> {
        None
    }
    pub fn busy() -> bool {
        false
    }
    pub fn fast_tree(_root: &Path, _cancel: &AtomicBool, _progress: &rf_win::diskusage::Progress) -> Option<rf_win::diskusage::DiskTree> {
        None
    }
    pub fn save_shortcut(_path: &Path, _d: &rf_win::shortcut::Details) -> Result<(), String> {
        Err("not supported on Linux".into())
    }
    pub fn eject_fake() -> bool {
        false
    }
    pub fn usb_stop(_letter: char) -> Result<String, String> {
        Err("not supported on Linux".into())
    }
    pub fn usb_resume(_device_id: &str) -> Result<(), String> {
        Err("not supported on Linux".into())
    }
    pub fn toggle(_on: bool, _cx: &mut App) {}
}

pub mod installer {
    use gpui_kit::{App, AsyncApp};
    use crate::settings::Settings;

    pub const REPO: &str = "https://github.com/TheHamiX/TurboFiles";
    pub const APP_ID: &str = "turbofiles";
    pub const DONATE: &str = "https://github.com/TheHamiX/TurboFiles";

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum State {
        NotInstalled,
        Store,
        StoreUpdate,
        Idle,
        Checking,
        UpToDate,
        Available(String),
        Downloading(String, u8),
        Ready(String),
        Failed(String),
    }

    pub fn window_app_id() -> &'static str {
        APP_ID
    }
    pub fn startup() {}
    pub fn state() -> State {
        State::NotInstalled
    }
    pub fn ready_since() -> Option<std::time::Instant> {
        None
    }
    pub fn is_important(_version: &str) -> bool {
        false
    }
    pub fn set_beta_updates(_on: bool) {}
    pub fn is_beta(version: &str) -> bool {
        version.contains('-')
    }
    pub fn version_full() -> String {
        "1.3.0-turbo.1".to_string()
    }
    pub fn version() -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
    pub fn check(_download: bool) {}
    pub fn download_available() {}
    pub async fn redraw_while_busy(_cx: &mut AsyncApp) {}
    pub fn spawn_checks(_cx: &mut App, _changed: impl Fn(&mut App) + 'static) {}
    pub fn restart_to_update() {}
    pub fn star_due(_s: &Settings) -> bool {
        false
    }
    pub fn donate_due(_s: &Settings) -> bool {
        false
    }
    pub fn donate_answered(_s: &mut Settings, _donated: bool) {}
    pub fn count_start(_cx: &mut App) {}
}

pub mod cursor_blur {
    use std::sync::atomic::AtomicBool;
    use crate::settings::Settings;

    pub static MAIN_OWNER: AtomicBool = AtomicBool::new(false);

    pub fn is_arg(first: Option<&str>) -> bool {
        first == Some("--cursor-blur")
    }
    pub fn run() -> i32 {
        0
    }
    pub fn sync(_s: &Settings) {}
}
