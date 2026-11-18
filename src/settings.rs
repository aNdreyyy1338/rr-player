use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::api::{self, Quality};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub volume: f32,
    pub muted: bool,
    pub favorites: Vec<u32>,
    pub last_station: Option<u32>,
    pub was_playing: bool,
    pub quality: Quality,
    pub window: Option<WindowGeometry>,
}

/// Outer position in physical pixels, inner size in logical points.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            muted: false,
            favorites: Vec::new(),
            last_station: None,
            was_playing: false,
            quality: Quality::High,
            window: None,
        }
    }
}

fn path() -> PathBuf {
    api::data_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Ok(json) = serde_json::to_string_pretty(self) else {
            return;
        };
        let path = path();
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    pub fn is_favorite(&self, id: u32) -> bool {
        self.favorites.contains(&id)
    }

    pub fn toggle_favorite(&mut self, id: u32) {
        if let Some(pos) = self.favorites.iter().position(|&f| f == id) {
            self.favorites.remove(pos);
        } else {
            self.favorites.push(id);
        }
    }
}
