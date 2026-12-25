//! Installs the real Android engine and checks that RAM and storage settings
//! take effect and that changing the storage keeps its contents.
//!
//! Needs about 12 GB of disk and hardware acceleration, so it only runs when
//! asked for: `cargo test --test android -- --ignored --nocapture`

use rojan_launcher::{avd, engine, sdk, settings::Settings};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HEADLESS: &[&str] = &["-no-window", "-no-audio", "-gpu", "swiftshader"];

fn wait_for(what: &str, minutes: u64, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(minutes * 60), "timed out: {what}");
        std::thread::sleep(Duration::from_secs(2));
    }
    println!("{what}: {:.0?}", started.elapsed());
}

fn shell(root: &Path, command: &str) -> String {
    engine::adb(root, &["shell", command]).unwrap()
}

/// Boots Android, runs `check`, and shuts it down again.
fn with_android(settings: &Settings, check: impl FnOnce(&Path)) {
    let root = &settings.root;
    let mut child = engine::start(settings, HEADLESS).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for("boot", 8, || {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("emulator exited: {status}, {:?}", engine::failure_reason(root));
            }
            engine::booted(root)
        });
        check(root);
    }));
    if let Err(panic) = result {
        println!("{}", std::fs::read_to_string(engine::log_file(root)).unwrap_or_default());
        child.kill().ok();
        std::panic::resume_unwind(panic);
    }
    engine::stop(root).unwrap();
    wait_for("shutdown", 3, || child.try_wait().unwrap().is_some() && !engine::running());
}

fn free_mb(root: &Path) -> u32 {
    let table = shell(root, "df -k /data");
    let row = table.lines().last().unwrap();
    row.split_whitespace().nth(3).unwrap().parse::<u32>().unwrap() / 1024
}

fn report_disk_use(root: &Path) {
    for file in ["userdata-qemu.img", "userdata-qemu.img.qcow2"] {
        let path = avd::folder(root).join(file);
        let size = path.metadata().map_or(0, |m| m.len()) >> 20;
        #[cfg(windows)]
        let real = rojan_launcher::host::allocated_bytes(&path) >> 20;
        #[cfg(unix)]
        let real = {
            use std::os::unix::fs::MetadataExt;
            path.metadata().map_or(0, |m| m.blocks() * 512) >> 20
        };
        println!("{file}: {size} MB, {real} MB on disk");
    }
}

/// The OpenGL ES version that the Play Store sees, such as 0x30001 for 3.1.
fn opengl_version(root: &Path) -> u32 {
    let features = shell(root, "pm list features");
    let version = features
        .lines()
        .find_map(|line| line.trim().strip_prefix("feature:reqGlEsVersion=0x"))
        .unwrap();
    u32::from_str_radix(version, 16).unwrap()
}

fn memory_mb(root: &Path) -> u32 {
    let info = shell(root, "cat /proc/meminfo");
    let total = info.lines().find(|line| line.starts_with("MemTotal")).unwrap();
    total.split_whitespace().nth(1).unwrap().parse::<u32>().unwrap() / 1024
}

fn install() -> PathBuf {
    let root = PathBuf::from(std::env::var_os("LAUNCHER_TEST_ROOT").expect("LAUNCHER_TEST_ROOT"));
    let started = Instant::now();
    let catalog = sdk::Catalog::fetch().unwrap();
    assert!(catalog.licenses.iter().all(|license| license.text.len() > 1000));
    sdk::install(&root, &catalog.missing(&root), &sdk::Progress::default()).unwrap();
    assert!(sdk::installed(&root));
    assert!(catalog.missing(&root).is_empty());
    println!("install: {:.0?}", started.elapsed());
    root
}

#[test]
#[ignore = "downloads about 2 GB and boots Android"]
fn ram_and_storage_changes_apply_and_keep_data() {
    let root = install();
    let mut settings = Settings {
        root: root.clone(),
        ram_mb: 2560,
        storage_gb: 8,
        capacity_gb: 24,
        cores: 2,
        ..Default::default()
    };
    with_android(&settings, |root| {
        println!("abis: {}", shell(root, "getprop ro.product.cpu.abilist").trim());
        let memory = memory_mb(root);
        println!("memory {memory} MB, free storage {} MB", free_mb(root));
        assert!((2200..=2560).contains(&memory), "RAM setting ignored: {memory}");
        assert!(opengl_version(root) >= 0x30000, "{:#x}", opengl_version(root));

        engine::set_storage(root, 8).unwrap();
        let small = free_mb(root);
        println!("free storage at 8 GB: {small} MB");
        assert!((4000..=8192).contains(&small), "storage setting ignored: {small}");

        shell(root, "echo keep-me > /sdcard/save.txt");
        shell(root, "dd if=/dev/urandom of=/sdcard/game.bin bs=1048576 count=300 2>/dev/null");
        std::fs::write(root.join("sum"), shell(root, "md5sum /sdcard/game.bin")).unwrap();

        // Grow and shrink while Android runs, but never into what games use.
        engine::set_storage(root, 16).unwrap();
        let large = free_mb(root);
        println!("free storage at 16 GB: {large} MB");
        assert!((7800..=8400).contains(&(large + 300 - small)), "didn't grow: {large}");
        engine::set_storage(root, 12).unwrap();
        println!("free storage at 12 GB: {} MB", free_mb(root));
        assert!(free_mb(root) < large - 3800, "didn't shrink");
        let refused = engine::set_storage(root, 0).unwrap_err().to_string();
        assert!(refused.contains("Remove some games"), "{refused}");

        engine::open_play_store(root).unwrap();
        println!("games: {:?}", engine::games(root).unwrap());
    });
    report_disk_use(&root);
    assert_eq!(avd::capacity_gb(&root), Some(24));

    settings.ram_mb = 3584;
    with_android(&settings, |root| {
        let memory = memory_mb(root);
        println!("memory {memory} MB, free storage {} MB", free_mb(root));
        assert!((3200..=3584).contains(&memory), "RAM change ignored: {memory}");
        assert_eq!(shell(root, "cat /sdcard/save.txt").trim(), "keep-me");
        let sum = std::fs::read_to_string(root.join("sum")).unwrap();
        assert_eq!(shell(root, "md5sum /sdcard/game.bin"), sum, "data was damaged");
    });

    // Nothing changed this time, so the saved state is used.
    with_android(&settings, |root| {
        assert_eq!(shell(root, "cat /sdcard/save.txt").trim(), "keep-me");
    });
    engine::stop_adb_server(&root);
}

/// Creates a large device, which must not fill the drive up front, and boots
/// it if this machine can.
#[cfg(windows)]
#[test]
#[ignore = "downloads about 2 GB and boots Android"]
fn android_runs_on_windows() {
    use rojan_launcher::host::{Virtualization, allocated_bytes, virtualization};

    let root = install();
    let settings = Settings {
        root: root.clone(),
        ram_mb: 2048,
        capacity_gb: 32,
        cores: 2,
        ..Default::default()
    };
    let mut args = HEADLESS.to_vec();
    let virtualization = virtualization();
    if virtualization != Virtualization::Ready {
        // The emulator only accepts this with ANDROID_I_WANT_MY_TCG=yes.
        args.extend(["-accel", "off"]);
    }
    let started = Instant::now();
    let mut child = engine::start(&settings, &args).unwrap();
    let overlay = avd::folder(&root).join("userdata-qemu.img.qcow2");
    wait_for("device created", 10, || {
        if let Some(status) = child.try_wait().unwrap() {
            println!("{}", std::fs::read_to_string(engine::log_file(&root)).unwrap());
            panic!("emulator exited: {status}");
        }
        overlay.exists() && engine::running()
    });
    let created = started.elapsed();
    if virtualization == Virtualization::Ready {
        wait_for("boot", 12, || engine::booted(&root));
        let opengl = opengl_version(&root);
        println!(
            "::notice title=Android on Windows::booted in {:.0?}, OpenGL ES {opengl:#x}",
            started.elapsed()
        );
        assert!(opengl >= 0x30000, "modern games would be hidden: {opengl:#x}");
    } else {
        println!("::warning title=Android on Windows::Not booted, no virtualization here");
        std::thread::sleep(Duration::from_secs(5));
    }
    report_disk_use(&root);
    println!("stop: {:?}", engine::stop(&root));
    wait_for("shutdown", 3, || child.try_wait().unwrap().is_some() && !engine::running());

    assert_eq!(avd::capacity_gb(&root), Some(32));
    let real = allocated_bytes(&avd::folder(&root).join("userdata-qemu.img")) >> 20;
    println!(
        "::notice title=New 32 GB device on Windows::{real} MB on disk, created in {created:.0?}, \
         virtualization {virtualization:?}"
    );
    assert!(real < 3000, "a new device takes {real} MB");
    engine::stop_adb_server(&root);
}
