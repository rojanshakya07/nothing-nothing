//! What the user chose, saved as JSON in `%APPDATA%\RojanLauncher`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Screen {
    Hd,
    HdPlus,
    FullHd,
}

impl Screen {
    pub const ALL: [Screen; 3] = [Screen::Hd, Screen::HdPlus, Screen::FullHd];

    pub fn label(self) -> &'static str {
        match self {
            Screen::Hd => "720p",
            Screen::HdPlus => "900p",
            Screen::FullHd => "1080p",
        }
    }

    /// Short side, long side and pixel density.
    pub fn pixels(self) -> (u32, u32, u32) {
        match self {
            Screen::Hd => (720, 1280, 240),
            Screen::HdPlus => (900, 1600, 280),
            Screen::FullHd => (1080, 1920, 320),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Folder that holds the Android engine and the virtual device.
    pub root: PathBuf,
    pub ram_mb: u32,
    /// Storage that Android may use. Can change at any time.
    pub storage_gb: u32,
    /// The most that `storage_gb` can reach, fixed when the device is created.
    pub capacity_gb: u32,
    pub cores: u32,
    pub screen: Screen,
    pub refresh_hz: u32,
    /// Save Android's state on exit so the next start takes seconds.
    pub quick_start: bool,
    /// Installed packages, remembered so they can be started while Android is off.
    pub games: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            ram_mb: 4096,
            storage_gb: 32,
            capacity_gb: 64,
            cores: 4,
            screen: Screen::Hd,
            refresh_hz: 60,
            quick_start: true,
            games: Vec::new(),
        }
    }
}

impl Settings {
    /// `%APPDATA%\RojanLauncher\settings.json`
    pub fn default_file() -> PathBuf {
        let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        base.join("RojanLauncher").join("settings.json")
    }

    /// Reads saved settings. A missing or damaged file means starting fresh.
    pub fn load(file: &Path) -> Self {
        fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // Write next to the real file, then swap, so a crash can't truncate it.
        let temp = file.with_extension("tmp");
        fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(&temp, file).context("Couldn't save your settings")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_round_trip_and_damage() {
        let folder = std::env::temp_dir().join(format!("launcher-settings-{}", std::process::id()));
        let file = folder.join("settings.json");
        assert_eq!(Settings::load(&file), Settings::default());

        let settings = Settings {
            ram_mb: 6144,
            screen: Screen::FullHd,
            games: vec!["com.example.game".into()],
            ..Default::default()
        };
        settings.save(&file).unwrap();
        assert_eq!(Settings::load(&file), settings);

        // Fields added in later versions fall back to their defaults.
        fs::write(&file, r#"{"ram_mb": 3072}"#).unwrap();
        assert_eq!(Settings::load(&file).ram_mb, 3072);
        assert_eq!(Settings::load(&file).storage_gb, 32);

        fs::write(&file, "{ not json").unwrap();
        assert_eq!(Settings::load(&file), Settings::default());
        fs::remove_dir_all(folder).unwrap();
    }
}
