//! The virtual Android device: its settings file and its storage.

use crate::sdk;
use crate::settings::Settings;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

pub const NAME: &str = "Games";
pub const MIN_RAM_MB: u32 = 2048;
/// The largest amount Google documents for the emulator.
pub const MAX_RAM_MB: u32 = 8192;
pub const MIN_STORAGE_GB: u32 = 8;

/// The largest device to create. Bigger ones waste space on bookkeeping.
pub const MAX_STORAGE_GB: u32 = 128;

const GB: u64 = 1 << 30;
/// Change this whenever Android has to start fresh once after an update, for
/// example because it is started with different options.
const LAUNCH_OPTIONS: &str = "gles3";
const CAPACITY_KEY: &str = "disk.dataPartition.size";

pub fn home(root: &Path) -> PathBuf {
    root.join("avd")
}

pub fn folder(root: &Path) -> PathBuf {
    home(root).join(format!("{NAME}.avd"))
}

/// Whether the device exists. It is created the first time Android starts.
pub fn exists(root: &Path) -> bool {
    folder(root).join("userdata-qemu.img").exists()
}

/// Storage the existing device was created with, or `None` before its first
/// start. Android encrypts its storage, so it can't be resized afterwards.
/// [`crate::engine::set_storage`] controls how much of it Android may use.
pub fn capacity_gb(root: &Path) -> Option<u32> {
    if !exists(root) {
        return None;
    }
    let config = fs::read_to_string(folder(root).join("config.ini")).ok()?;
    parse_capacity(&config)
}

fn parse_capacity(config: &str) -> Option<u32> {
    let value = config.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == CAPACITY_KEY).then(|| value.trim())
    })?;
    // The emulator may rewrite the value in bytes.
    match value.strip_suffix(['G', 'g']) {
        Some(gb) => gb.parse().ok(),
        None => value.parse::<u64>().ok().map(|bytes| (bytes / GB) as u32),
    }
}

/// Disk space that the device's saved data takes up.
pub fn used_bytes(root: &Path) -> u64 {
    fs::metadata(folder(root).join("userdata-qemu.img.qcow2")).map_or(0, |file| file.len())
}

/// Writes the settings. Returns whether something changed that makes a saved
/// Android state unusable.
pub fn prepare(settings: &Settings) -> Result<bool> {
    write_config(settings)
}

fn write_config(settings: &Settings) -> Result<bool> {
    let folder = folder(&settings.root);
    fs::create_dir_all(&folder)?;
    let pointer = [
        ("avd.ini.encoding", "UTF-8".into()),
        ("path", folder.display().to_string()),
        ("target", format!("android-{}", sdk::API)),
    ];
    update_ini(&home(&settings.root).join(format!("{NAME}.ini")), &pointer)?;
    update_ini(&folder.join("config.ini"), &device_config(settings))
}

fn device_config(settings: &Settings) -> Vec<(&'static str, String)> {
    let (width, height, density) = settings.screen.pixels();
    let capacity = capacity_gb(&settings.root).unwrap_or(settings.capacity_gb);
    let image = format!("{}{}", sdk::image_folder().display(), std::path::MAIN_SEPARATOR);
    vec![
        ("avd.ini.encoding", "UTF-8".into()),
        ("AvdId", NAME.into()),
        ("avd.ini.displayname", NAME.into()),
        ("PlayStore.enabled", "true".into()),
        ("tag.id", sdk::IMAGE_TAG.into()),
        ("tag.display", "Google Play".into()),
        ("abi.type", "x86_64".into()),
        ("image.sysdir.1", image),
        ("hw.cpu.arch", "x86_64".into()),
        ("hw.cpu.ncore", settings.cores.to_string()),
        ("hw.ramSize", settings.ram_mb.to_string()),
        (CAPACITY_KEY, format!("{capacity}G")),
        // Takes up only as much of the drive as Android has filled.
        ("userdata.useQcow2", "yes".into()),
        // Not read by the emulator. A change makes `prepare` drop the saved state.
        ("launcher.options", LAUNCH_OPTIONS.into()),
        ("hw.lcd.width", width.to_string()),
        ("hw.lcd.height", height.to_string()),
        ("hw.lcd.density", density.to_string()),
        ("hw.lcd.vsync", settings.refresh_hz.to_string()),
        ("hw.initialOrientation", "landscape".into()),
        ("hw.gpu.enabled", "yes".into()),
        ("hw.gpu.mode", "auto".into()),
        ("hw.keyboard", "yes".into()),
        ("hw.mainKeys", "no".into()),
        // Hardware games don't need, left out to save memory.
        ("hw.camera.back", "none".into()),
        ("hw.camera.front", "none".into()),
        ("hw.audioInput", "no".into()),
        ("hw.sdCard", "no".into()),
    ]
}

/// Sets `values` in an ini file and keeps every other line, since the emulator
/// stores its own keys there. Returns whether an existing file changed.
fn update_ini(file: &Path, values: &[(&str, String)]) -> Result<bool> {
    let old = fs::read_to_string(file).unwrap_or_default();
    let new = merge_ini(&old, values);
    if new == old {
        return Ok(false);
    }
    fs::write(file, new).with_context(|| format!("Couldn't write {}", file.display()))?;
    Ok(!old.is_empty())
}

fn merge_ini(old: &str, values: &[(&str, String)]) -> String {
    let key_of = |line: &str| line.split('=').next().unwrap_or_default().trim().to_owned();
    let mut seen = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for line in old.lines() {
        let key = key_of(line);
        match values.iter().find(|(name, _)| *name == key) {
            Some((name, value)) => {
                seen.push(*name);
                lines.push(format!("{name}={value}"));
            }
            None => lines.push(line.to_owned()),
        }
    }
    let new_keys = values.iter().filter(|(name, _)| !seen.contains(name));
    lines.extend(new_keys.map(|(name, value)| format!("{name}={value}")));
    lines.join("\n") + "\n"
}

/// Deletes the device with everything installed in it. Android must be off.
pub fn erase(root: &Path) -> Result<()> {
    let folder = folder(root);
    if folder.exists() {
        fs::remove_dir_all(folder).context("Couldn't erase Android. Is it still running?")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_updates_keep_the_emulators_own_keys() {
        let old = "hw.ramSize = 2048\nfastboot.chosenSnapshotFile=\nabi.type=x86_64\n";
        let values = [("hw.ramSize", "4096".to_owned()), ("hw.cpu.ncore", "6".to_owned())];
        let new = merge_ini(old, &values);
        assert_eq!(
            new,
            "hw.ramSize=4096\nfastboot.chosenSnapshotFile=\nabi.type=x86_64\nhw.cpu.ncore=6\n"
        );
        assert_eq!(merge_ini(&new, &values), new);
    }

    #[test]
    fn reports_changes_only_for_an_existing_device() {
        let root = std::env::temp_dir().join(format!("launcher-avd-{}", std::process::id()));
        let mut settings = Settings {
            root: root.clone(),
            ..Default::default()
        };
        assert!(!prepare(&settings).unwrap(), "first start");
        assert!(!prepare(&settings).unwrap(), "nothing changed");
        settings.ram_mb = 6144;
        assert!(prepare(&settings).unwrap(), "RAM changed");
        let config = fs::read_to_string(folder(&root).join("config.ini")).unwrap();
        assert!(config.contains("hw.ramSize=6144\n"));
        assert!(config.contains("disk.dataPartition.size=64G\n"));

        // Once the device exists, its capacity stays what it was created with.
        assert_eq!(capacity_gb(&root), None);
        fs::write(folder(&root).join("userdata-qemu.img"), "").unwrap();
        settings.capacity_gb = 100;
        assert!(!prepare(&settings).unwrap(), "capacity is fixed");
        assert_eq!(capacity_gb(&root), Some(64));
        assert_eq!(parse_capacity("disk.dataPartition.size = 17179869184"), Some(16));
        erase(&root).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
