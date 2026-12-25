//! Starts and stops Android and talks to it over adb.

use crate::avd;
use crate::sdk::{Part, program};
use crate::settings::Settings;
use anyhow::{Context, Result, bail, ensure};
use std::fs::{self, File};
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Away from the usual 5554 and 5037, so Android Studio can run alongside.
const CONSOLE_PORT: u16 = 5584;
const SERIAL: &str = "emulator-5584";
const ADB_SERVER_PORT: &str = "5038";

const QUICK: Duration = Duration::from_secs(15);
const PLAY_STORE: &str = "com.android.vending";

/// Hides the console window that Windows would otherwise open.
fn quiet(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.stdin(Stdio::null())
}

/// Runs a command to completion and returns what it printed. A command that
/// fails or takes too long is an error.
fn run(command: &mut Command, limit: Duration) -> Result<String> {
    let mut child = quiet(command)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Couldn't run {}", command.get_program().display()))?;
    let collect = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                pipe.read_to_end(&mut bytes).ok();
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = collect(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = collect(child.stderr.take().map(|p| Box::new(p) as _));

    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().ok();
            child.wait().ok();
            bail!("Android didn't answer in time");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout.join().unwrap_or_default();
    if !status.success() {
        let stderr = stderr.join().unwrap_or_default();
        let output = format!("{stdout}\n{stderr}");
        bail!("{}", last_line(&output).unwrap_or("The command failed"));
    }
    Ok(stdout)
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).rfind(|line| !line.is_empty())
}

fn with_env<'a>(command: &'a mut Command, root: &Path) -> &'a mut Command {
    let sdk = root.join("sdk");
    command
        .env("ANDROID_HOME", &sdk)
        .env("ANDROID_SDK_ROOT", &sdk)
        .env("ANDROID_AVD_HOME", avd::home(root))
        .env("ANDROID_ADB_SERVER_PORT", ADB_SERVER_PORT)
}

fn adb_command(root: &Path) -> Command {
    let mut command = Command::new(Part::PlatformTools.folder(root).join(program("adb")));
    with_env(&mut command, root);
    command
}

/// The adb server keeps its parent's output pipes open, so it is started on
/// its own rather than by the first command that needs it.
fn start_adb_server(root: &Path) {
    quiet(adb_command(root).arg("start-server"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();
}

pub fn stop_adb_server(root: &Path) {
    run(adb_command(root).arg("kill-server"), QUICK).ok();
}

pub fn adb(root: &Path, args: &[&str]) -> Result<String> {
    run(adb_command(root).args(["-s", SERIAL]).args(args), QUICK)
}

pub fn log_file(root: &Path) -> PathBuf {
    root.join("logs").join("android.log")
}

/// Starts Android with the current settings. `extra` goes to the emulator as is.
pub fn start(settings: &Settings, extra: &[&str]) -> Result<Child> {
    let root = &settings.root;
    let changed = avd::prepare(settings)?;
    let log = log_file(root);
    fs::create_dir_all(root.join("logs"))?;
    let log = File::create(log)?;
    // Creates the adb key that Android has to trust from its first start.
    start_adb_server(root);

    let mut command = Command::new(Part::Emulator.folder(root).join(program("emulator")));
    with_env(&mut command, root)
        .args(["-avd", avd::NAME, "-port", &CONSOLE_PORT.to_string()])
        .args(["-no-boot-anim", "-no-metrics", "-netfast"])
        // On Windows the engine otherwise claims to support only OpenGL ES 2,
        // and the Play Store then hides every game that needs version 3.
        .args(["-feature", "GLESDynamicVersion"]);
    if !settings.quick_start {
        command.arg("-no-snapshot");
    } else if changed {
        command.arg("-no-snapshot-load");
    }
    quiet(command.args(extra))
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context("Couldn't start the Android engine")
}

/// Whether Android is on, including one started before this launcher opened.
pub fn running() -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, CONSOLE_PORT));
    TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

/// Whether Android is ready to play. It reports that it has booted slightly
/// before shared storage appears, and games look for their files there.
pub fn booted(root: &Path) -> bool {
    let ready = "[ \"$(getprop sys.boot_completed)\" = 1 ] && [ -d /sdcard/Android ] && echo ready";
    adb(root, &["shell", ready]).is_ok_and(|out| out.trim() == "ready")
}

/// A file inside Android that holds back the storage it isn't allowed to use.
/// It only reserves space, so it takes up nothing on the PC's drive.
const RESERVE: &str = "/data/local/tmp/.launcher-reserve";
/// Room Android needs to keep working when its storage shrinks.
const BREATHING_ROOM_MB: u64 = 1024;

/// Sets how much storage Android may use. Works while Android is running and
/// leaves games alone, whether the storage grows or shrinks.
pub fn set_storage(root: &Path, gb: u32) -> Result<()> {
    let capacity = avd::capacity_gb(root).context("Android has no storage yet")?;
    let wanted = u64::from(capacity.saturating_sub(gb)) * 1024;
    let state = adb(
        root,
        &["shell", &format!("stat -c %s {RESERVE} 2>/dev/null || echo 0; df -k /data")],
    )?;
    let (reserved, free) = parse_storage(&state).context("Couldn't read Android's storage")?;
    if wanted == reserved {
        return Ok(());
    }
    if wanted < reserved {
        adb(root, &["shell", &format!("truncate -s {wanted}M {RESERVE}")])?;
        return Ok(());
    }
    ensure!(
        wanted - reserved + BREATHING_ROOM_MB <= free,
        "Android already uses too much to shrink its storage to {gb} GB. Remove some games first."
    );
    let (bytes, old) = (wanted << 20, reserved << 20);
    adb(
        root,
        &[
            "shell",
            &format!("fallocate -l {bytes} {RESERVE} || {{ truncate -s {old} {RESERVE}; false; }}"),
        ],
    )
    .context("Couldn't change Android's storage")?;
    Ok(())
}

/// Reads the reserve's size and the free space, both in MB.
fn parse_storage(state: &str) -> Option<(u64, u64)> {
    let mut lines = state.lines().filter(|line| !line.trim().is_empty());
    let reserved: u64 = lines.next()?.trim().parse().ok()?;
    let free: u64 = lines.next_back()?.split_whitespace().nth(3)?.parse().ok()?;
    Some((reserved >> 20, free >> 10))
}

/// Asks Android to shut down. With quick start on, the emulator saves its
/// state first, so it can take a while until `running` turns false.
pub fn stop(root: &Path) -> Result<()> {
    adb(root, &["shell", "sync"]).ok();
    adb(root, &["emu", "kill"]).map(drop)
}

/// The most useful line of the log after Android failed to start.
pub fn failure_reason(root: &Path) -> Option<String> {
    let log = fs::read(log_file(root)).ok()?;
    reason_in(&String::from_utf8_lossy(&log))
}

fn reason_in(log: &str) -> Option<String> {
    let line = ["FATAL", "ERROR", "PANIC"]
        .iter()
        .find_map(|level| log.lines().find(|line| line.trim_start().starts_with(level)))?;
    let message = line.rsplit_once('|').map_or(line, |(_, message)| message);
    Some(message.trim().to_owned())
}

/// Installed apps that can be opened and didn't come with Android, by name.
pub fn games(root: &Path) -> Result<Vec<String>> {
    let list = adb(
        root,
        &[
            "shell",
            "pm list packages -3; cmd package query-activities --brief --components \
             -a android.intent.action.MAIN -c android.intent.category.LAUNCHER",
        ],
    )?;
    Ok(parse_packages(&list))
}

/// Takes `package:<id>` lines for installed apps and `<id>/<activity>` lines
/// for everything that can be opened, and keeps the ids that are in both.
fn parse_packages(list: &str) -> Vec<String> {
    let lines = || list.lines().map(str::trim);
    let mut packages: Vec<String> = lines()
        .filter_map(|line| line.strip_prefix("package:"))
        .filter(|id| lines().any(|line| line.split_once('/').is_some_and(|(app, _)| app == *id)))
        .map(str::to_owned)
        .collect();
    packages.sort_by_key(|package| game_name(package));
    packages
}

/// A readable name from a package id: `com.studio.space_race` is "Space race".
pub fn game_name(package: &str) -> String {
    const NOISE: [&str; 8] = ["android", "app", "game", "games", "mobile", "global", "gp", "free"];
    let part = package
        .rsplit('.')
        .find(|part| part.len() > 1 && !NOISE.contains(&part.to_lowercase().as_str()))
        .unwrap_or(package);
    let words = part.replace(['_', '-'], " ");
    let mut letters = words.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

pub fn launch(root: &Path, package: &str) -> Result<()> {
    let launcher = "android.intent.category.LAUNCHER";
    adb(root, &["shell", "monkey", "-p", package, "-c", launcher, "1"])
        .map(drop)
        .with_context(|| format!("Couldn't start {}", game_name(package)))
}

pub fn open_play_store(root: &Path) -> Result<()> {
    launch(root, PLAY_STORE).context("Couldn't open the Play Store")
}

pub fn install_apk(root: &Path, apk: &Path) -> Result<()> {
    let mut command = adb_command(root);
    command.args(["-s", SERIAL, "install", "-r"]).arg(apk);
    match run(&mut command, Duration::from_secs(900)) {
        Ok(_) => Ok(()),
        Err(error) => bail!("{}", explain_install_error(&error.to_string())),
    }
}

fn explain_install_error(error: &str) -> String {
    let known = [
        ("INSUFFICIENT_STORAGE", "Android is out of storage. Add more, then try again."),
        ("NO_MATCHING_ABIS", "This game's code can't run on a PC."),
        ("MISSING_SPLIT", "This APK is only one piece of the game. Install it from the Play Store."),
        ("OLDER_SDK", "This game needs a newer Android version."),
        ("UPDATE_INCOMPATIBLE", "Another version of this game is installed. Uninstall it first."),
    ];
    known
        .iter()
        .find(|(code, _)| error.contains(code))
        .map_or_else(|| format!("Couldn't install the APK: {error}"), |(_, text)| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_games_from_package_ids() {
        assert_eq!(game_name("com.supercell.clashofclans"), "Clashofclans");
        assert_eq!(game_name("com.studio.space_race.android"), "Space race");
        assert_eq!(game_name("com.game"), "Com");
        assert_eq!(game_name("app"), "App");
        let list = "package:com.b.zebra\r\npackage:com.google.ar.core\r\npackage:com.a.apple\r\n\
                    com.android.settings/.Settings\r\ncom.a.apple/.Main\r\ncom.b.zebra/com.unity.Player\r\n";
        assert_eq!(parse_packages(list), ["com.a.apple", "com.b.zebra"]);
    }

    #[test]
    fn reads_storage_state() {
        let state = "8589934592\nFilesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/dm-5 8125880 524288 7601592 7% /data\n";
        assert_eq!(parse_storage(state), Some((8192, 7423)));
        assert_eq!(parse_storage("error: device offline"), None);
    }

    #[test]
    fn explains_failures() {
        let error = "adb: failed to install x.apk: Failure [INSTALL_FAILED_NO_MATCHING_ABIS: res=-113]";
        assert!(explain_install_error(error).contains("can't run on a PC"));
        assert!(explain_install_error("offline").ends_with("offline"));
        let log = "INFO    | Android emulator\nWARNING | slow\nFATAL   | Not enough space to create userdata partition.\n";
        assert_eq!(
            reason_in(log).as_deref(),
            Some("Not enough space to create userdata partition.")
        );
        assert_eq!(reason_in("INFO | fine"), None);
    }
}
