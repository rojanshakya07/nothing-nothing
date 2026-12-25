//! The virtual Android device: its settings file and its storage.

use crate::engine;
use crate::sdk::{self, Part};
use crate::settings::Settings;
use anyhow::{Context, Result, bail, ensure};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const NAME: &str = "Games";
pub const MIN_RAM_MB: u32 = 2048;
/// The largest amount Google documents for the emulator.
pub const MAX_RAM_MB: u32 = 8192;
pub const MIN_STORAGE_GB: u32 = 8;

const GB: u64 = 1 << 30;

pub fn home(root: &Path) -> PathBuf {
    root.join("avd")
}

pub fn folder(root: &Path) -> PathBuf {
    home(root).join(format!("{NAME}.avd"))
}

/// Android's storage. The emulator never writes to this file after creating
/// it: everything Android saves goes to the overlay next to it.
fn storage_file(root: &Path) -> PathBuf {
    folder(root).join("userdata-qemu.img")
}

fn overlay_file(root: &Path) -> PathBuf {
    folder(root).join("userdata-qemu.img.qcow2")
}

/// Size of the existing device's storage, or `None` before its first start.
pub fn storage_gb(root: &Path) -> Option<u32> {
    let size = fs::metadata(storage_file(root)).ok()?.len();
    Some((size / GB) as u32)
}

/// Disk space that the device's saved data takes up.
pub fn used_bytes(root: &Path) -> u64 {
    fs::metadata(overlay_file(root)).map_or(0, |file| file.len())
}

/// Writes the settings and enlarges the storage if needed. Returns whether a
/// saved Android state can't be used any more because something changed.
pub fn prepare(settings: &Settings) -> Result<bool> {
    let root = &settings.root;
    let changed = write_config(settings)?;
    if storage_gb(root).is_some_and(|now| now < settings.storage_gb) {
        grow_storage(root, settings.storage_gb)?;
        return Ok(true);
    }
    Ok(changed)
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
        ("disk.dataPartition.size", format!("{}G", settings.storage_gb)),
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

/// Enlarges the storage and keeps its contents. Android must be off.
///
/// The emulator can enlarge storage itself, but it does so by deleting the
/// overlay, which is where installed games live. So the overlay is merged into
/// the base file first, and only then is the file system enlarged.
fn grow_storage(root: &Path, gb: u32) -> Result<()> {
    let base = storage_file(root);
    let overlay = overlay_file(root);
    if overlay.exists() {
        // `-d` leaves the overlay intact, so an interruption here loses nothing.
        let mut commit = tool(root, "qemu-img")?;
        commit
            .args(["commit", "-q", "-d", "-f", "qcow2"])
            .arg(&overlay)
            .current_dir(folder(root));
        engine::run(&mut commit, HALF_HOUR).context("Couldn't prepare the storage")?;
        // The saved state belongs to the old storage.
        let snapshots = folder(root).join("snapshots");
        if snapshots.exists() {
            fs::remove_dir_all(snapshots)?;
        }
        fs::remove_file(&overlay)?;
    }
    ensure!(
        is_ext4(&base)?,
        "This device's storage can't be enlarged. Erase Android to change it"
    );

    // Exit codes 1 and 2 mean problems were found and fixed.
    let mut check = tool(root, "e2fsck")?;
    let status = engine::quiet(&mut check).args(["-f", "-y"]).arg(&base).output()?.status;
    if !matches!(status.code(), Some(0..=2)) {
        bail!("Android's storage has errors that couldn't be repaired ({status})");
    }
    let mut resize = tool(root, "resize2fs")?;
    resize.arg("-f").arg(&base).arg(format!("{}M", gb as u64 * 1024));
    engine::run(&mut resize, HALF_HOUR).context("Couldn't enlarge the storage")?;
    Ok(())
}

const HALF_HOUR: Duration = Duration::from_secs(1800);

/// A helper program that ships with the emulator.
fn tool(root: &Path, name: &str) -> Result<Command> {
    let folder = Part::Emulator.folder(root);
    let name = sdk::program(name);
    [folder.join(&name), folder.join("bin64").join(&name)]
        .into_iter()
        .find(|path| path.is_file())
        .map(Command::new)
        .with_context(|| format!("The emulator is missing {name}"))
}

fn is_ext4(file: &Path) -> Result<bool> {
    let mut file = File::open(file)?;
    let mut magic = [0; 2];
    file.seek(SeekFrom::Start(1080))?;
    file.read_exact(&mut magic)?;
    Ok(magic == [0x53, 0xEF])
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
        assert!(config.contains("disk.dataPartition.size=32G\n"));
        assert_eq!(storage_gb(&root), None);
        erase(&root).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
