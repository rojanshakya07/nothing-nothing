//! Installs the real Android engine and checks that RAM and storage settings
//! take effect and that enlarging the storage keeps its contents.
//!
//! Needs about 12 GB of disk and hardware acceleration, so it only runs when
//! asked for: `cargo test --test android -- --ignored --nocapture`

use android_launcher::{avd, engine, sdk, settings::Settings};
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

fn data_size_mb(root: &Path) -> u32 {
    let table = shell(root, "df -k /data");
    let row = table.lines().last().unwrap();
    row.split_whitespace().nth(1).unwrap().parse::<u32>().unwrap() / 1024
}

fn memory_mb(root: &Path) -> u32 {
    let info = shell(root, "cat /proc/meminfo");
    let total = info.lines().find(|line| line.starts_with("MemTotal")).unwrap();
    total.split_whitespace().nth(1).unwrap().parse::<u32>().unwrap() / 1024
}

#[test]
#[ignore = "downloads about 2 GB and boots Android"]
fn ram_and_storage_changes_apply_and_keep_data() {
    let root = PathBuf::from(std::env::var_os("LAUNCHER_TEST_ROOT").expect("LAUNCHER_TEST_ROOT"));
    let catalog = sdk::Catalog::fetch().unwrap();
    assert!(catalog.licenses.iter().all(|license| license.text.len() > 1000));
    sdk::install(&root, &catalog.missing(&root), &sdk::Progress::default()).unwrap();
    assert!(sdk::installed(&root));
    assert!(catalog.missing(&root).is_empty());

    let mut settings = Settings {
        root: root.clone(),
        ram_mb: 2560,
        storage_gb: 8,
        cores: 2,
        ..Default::default()
    };
    with_android(&settings, |root| {
        println!("abis: {}", shell(root, "getprop ro.product.cpu.abilist").trim());
        println!("mount: {}", shell(root, "mount | grep ' /data '").trim());
        let (memory, data) = (memory_mb(root), data_size_mb(root));
        println!("memory {memory} MB, data {data} MB");
        assert!((2200..=2560).contains(&memory), "RAM setting ignored: {memory}");
        assert!((6500..=8192).contains(&data), "storage setting ignored: {data}");
        shell(root, "echo keep-me > /sdcard/save.txt");
        shell(root, "dd if=/dev/urandom of=/sdcard/game.bin bs=1048576 count=300 2>/dev/null");
        std::fs::write(root.join("sum"), shell(root, "md5sum /sdcard/game.bin")).unwrap();
        engine::open_play_store(root).unwrap();
        println!("games: {:?}", engine::games(root).unwrap());
    });
    assert_eq!(avd::storage_gb(&root), Some(8));

    settings.ram_mb = 3584;
    settings.storage_gb = 16;
    with_android(&settings, |root| {
        let (memory, data) = (memory_mb(root), data_size_mb(root));
        println!("memory {memory} MB, data {data} MB");
        assert!((3200..=3584).contains(&memory), "RAM change ignored: {memory}");
        assert!((14000..=16384).contains(&data), "storage change ignored: {data}");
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
