// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

//! No-op `gpui_windows` shim for non-Windows builds (Linux / macOS).

use std::sync::atomic::AtomicBool;

pub static KEEP_ACTIVE_LOOK: AtomicBool = AtomicBool::new(false);
pub static SMOOTH_SCROLL: AtomicBool = AtomicBool::new(true);

pub fn set_frame_dark(_dark: Option<bool>) {}

pub mod dnd_hint {
    use std::path::PathBuf;
    pub const NONE: u32 = 0;
    pub const COPY: u32 = 1;
    pub const MOVE: u32 = 2;
    pub const LINK: u32 = 4;

    pub fn set(_bits: u32) {}
    pub fn allowed() -> u32 {
        COPY | MOVE | LINK
    }
    pub fn right_button() -> bool {
        false
    }
    pub fn set_virtual_reader(_f: fn(*mut std::ffi::c_void, bool) -> Option<Vec<PathBuf>>) {}
    pub fn set_drop_keeper(_f: fn(Vec<PathBuf>) -> Vec<PathBuf>) {}
}

pub mod hybrid {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RendererMode {
        Auto,
        Gpu,
        Cpu,
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct LoadSnapshot {
        pub gpu_percent: Option<f32>,
        pub cpu_percent: Option<f32>,
        pub last_frame_ms: f32,
    }

    pub fn set_fast_start(_on: bool) {}
    pub fn gpu_device_ms() -> Option<u32> {
        None
    }
    pub fn switch_count() -> u64 {
        0
    }
    pub fn mode() -> RendererMode {
        RendererMode::Gpu
    }
    pub fn set_mode(_mode: RendererMode) {}
    pub fn current_backend_label() -> &'static str {
        "GPU"
    }
    pub fn load_snapshot() -> LoadSnapshot {
        LoadSnapshot::default()
    }
}
