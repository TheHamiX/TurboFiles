// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

use std::path::{Path, PathBuf};

use libadwaita as adw;
use serde::{Deserialize, Serialize};

pub const MIN_ICON_SIZE: i32 = 48;
pub const MAX_ICON_SIZE: i32 = 144;
pub const DEFAULT_ICON_SIZE: i32 = 72;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RusSettings {
    pub theme: String,
    pub view_mode: String,
    pub grid_icon_size: i32,
    pub show_hidden: bool,
    pub show_inspector: bool,
    pub bookmarks: Vec<PathBuf>,
    pub starred: Vec<PathBuf>,
    pub window_width: i32,
    pub window_height: i32,
}

impl Default for RusSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            view_mode: "grid".to_string(),
            grid_icon_size: DEFAULT_ICON_SIZE,
            show_hidden: false,
            show_inspector: false,
            bookmarks: Vec::new(),
            starred: Vec::new(),
            window_width: 1240,
            window_height: 780,
        }
    }
}

impl RusSettings {
    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("turbofiles")
            .join("rusfiles.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let mut parsed: Self = serde_json::from_str(&raw).unwrap_or_default();
        parsed.normalize();
        parsed
    }

    pub fn normalize(&mut self) {
        self.grid_icon_size = self.grid_icon_size.clamp(MIN_ICON_SIZE, MAX_ICON_SIZE);
        self.window_width = self.window_width.max(720);
        self.window_height = self.window_height.max(480);
        match self.theme.as_str() {
            "system" | "light" | "dark" => {}
            _ => self.theme = "system".to_string(),
        }
        match self.view_mode.as_str() {
            "list" | "grid" => {}
            _ => self.view_mode = "list".to_string(),
        }
    }

    pub fn save(&self) {
        let path = Self::config_path();
        self.save_to(&path);
    }

    pub fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn apply_theme(&self) {
        let scheme = match self.theme.as_str() {
            "light" => adw::ColorScheme::ForceLight,
            "dark" => adw::ColorScheme::ForceDark,
            _ => adw::ColorScheme::Default,
        };
        adw::StyleManager::default().set_color_scheme(scheme);
    }

    pub fn is_bookmarked(&self, path: &Path) -> bool {
        self.bookmarks.iter().any(|b| b == path)
    }

    /// Adds `path` if absent or removes it if present; returns `true` if now bookmarked.
    pub fn toggle_bookmark(&mut self, path: PathBuf) -> bool {
        if let Some(idx) = self.bookmarks.iter().position(|b| b == &path) {
            self.bookmarks.remove(idx);
            false
        } else {
            self.bookmarks.push(path);
            true
        }
    }

    pub fn is_starred(&self, path: &Path) -> bool {
        self.starred.iter().any(|s| s == path)
    }

    /// Adds `path` to Starred if absent or removes it if present; returns `true` if now starred.
    pub fn toggle_star(&mut self, path: PathBuf) -> bool {
        if let Some(idx) = self.starred.iter().position(|s| s == &path) {
            self.starred.remove(idx);
            false
        } else {
            self.starred.push(path);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_clamp() {
        let dir = std::env::temp_dir().join(format!("rusfiles-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("rusfiles.json");

        let mut cfg = RusSettings {
            theme: "dark".into(),
            view_mode: "grid".into(),
            grid_icon_size: 400,
            show_hidden: true,
            show_inspector: true,
            bookmarks: vec![PathBuf::from("/tmp")],
            starred: vec![PathBuf::from("/tmp/example.txt")],
            window_width: 1400,
            window_height: 900,
        };
        cfg.normalize();
        assert_eq!(cfg.grid_icon_size, MAX_ICON_SIZE);
        cfg.save_to(&file);

        let loaded = RusSettings::load_from(&file);
        assert_eq!(loaded, cfg);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmark_toggle_works() {
        let mut cfg = RusSettings::default();
        let target = PathBuf::from("/home/test/Projects");
        assert!(!cfg.is_bookmarked(&target));
        assert!(cfg.toggle_bookmark(target.clone()));
        assert!(cfg.is_bookmarked(&target));
        assert!(!cfg.toggle_bookmark(target.clone()));
        assert!(!cfg.is_bookmarked(&target));
    }
}
