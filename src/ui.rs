//! The launcher window.

use rojan_launcher::host::{self, Memory, Virtualization};
use rojan_launcher::sdk::{self, Catalog, Progress};
use rojan_launcher::settings::{Screen, Settings};
use rojan_launcher::{avd, engine};
use anyhow::Result;
use gpui::{
    AnyElement, App, Bounds, Context, Div, ElementId, ExternalPaths, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions, Pixels, PromptLevel,
    SharedString, Stateful, TitlebarOptions, Window, WindowBounds, WindowOptions, canvas, div,
    prelude::*, px, relative, rgb, size,
};
use std::cell::Cell;
use std::path::PathBuf;
use std::process::Child;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BACKGROUND: u32 = 0x0f1211;
const PANEL: u32 = 0x181c1a;
const RAISED: u32 = 0x242a27;
const RAISED_HOVER: u32 = 0x2f3733;
const TEXT: u32 = 0xe9eeeb;
const MUTED: u32 = 0x93a099;
const ACCENT: u32 = 0x3ddc84;
const ACCENT_HOVER: u32 = 0x62e69d;
const ON_ACCENT: u32 = 0x06210f;
const WARNING: u32 = 0xf2b94b;
const ERROR: u32 = 0xff8a7a;

const GB: u64 = 1 << 30;
/// Disk space that is always left for Windows.
const SPARE_DISK_GB: u32 = 5;
/// Memory that is always left for Windows.
const SPARE_RAM_MB: u32 = 3072;

pub fn run() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.), px(660.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(840.), px(600.))),
            titlebar: Some(TitlebarOptions {
                title: Some("RojanLauncher".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };
        cx.open_window(options, |_, cx| cx.new(Launcher::new))
            .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Off,
    Starting,
    On,
    Stopping,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Knob {
    Ram,
    Storage,
    Cores,
}

struct Limits {
    min: u32,
    max: u32,
    step: u32,
}

impl Limits {
    fn snap(&self, value: u32) -> u32 {
        let steps = (value.saturating_sub(self.min) + self.step / 2) / self.step;
        (self.min + steps * self.step).clamp(self.min, self.max)
    }

    fn fraction(&self, value: u32) -> f32 {
        let span = self.max.saturating_sub(self.min).max(1);
        (value.saturating_sub(self.min) as f32 / span as f32).clamp(0., 1.)
    }

    fn at(&self, fraction: f32) -> u32 {
        let span = self.max.saturating_sub(self.min) as f32;
        self.snap(self.min + (span * fraction.clamp(0., 1.)).round() as u32)
    }
}

/// What a background check of Android found.
struct Probe {
    running: bool,
    booted: bool,
    games: Option<Vec<String>>,
}

struct Launcher {
    file: PathBuf,
    settings: Settings,

    memory: Memory,
    threads: u32,
    virtualization: Virtualization,
    restart_needed: bool,
    free_disk: u64,
    /// The most storage the existing device can use.
    capacity: Option<u32>,

    installed: bool,
    catalog: Option<Catalog>,
    progress: Option<Arc<Progress>>,

    phase: Phase,
    since: Instant,
    /// The engine is being prepared and has no process yet.
    preparing: bool,
    child: Option<Child>,
    /// Settings that the running Android was started with.
    active: Option<Settings>,
    play_next: Option<String>,
    installing_apk: bool,

    notice: Option<(SharedString, u32)>,
    dragging: Option<Knob>,
    tracks: [Rc<Cell<Bounds<Pixels>>>; 3],
}

impl Launcher {
    fn new(cx: &mut Context<Self>) -> Self {
        let file = Settings::default_file();
        let mut settings = Settings::load(&file);
        if settings.root.as_os_str().is_empty() {
            settings.root = host::roomiest_drive().join("RojanLauncher");
        }
        let mut launcher = Self {
            file,
            settings,
            memory: Memory::default(),
            threads: host::cpu_threads(),
            virtualization: host::virtualization(),
            restart_needed: false,
            free_disk: 0,
            capacity: None,
            installed: false,
            catalog: None,
            progress: None,
            phase: Phase::Off,
            since: Instant::now(),
            preparing: false,
            child: None,
            active: None,
            play_next: None,
            installing_apk: false,
            notice: None,
            dragging: None,
            tracks: Default::default(),
        };
        launcher.refresh_host();
        launcher.fit_settings();
        if !launcher.installed {
            launcher.fetch_catalog(cx);
        }
        launcher.watch(cx);
        launcher
    }

    // ---- State ----

    fn refresh_host(&mut self) {
        self.memory = host::memory();
        self.free_disk = host::free_disk_bytes(&self.settings.root);
        self.capacity = avd::capacity_gb(&self.settings.root);
        self.installed = self.progress.is_none() && sdk::installed(&self.settings.root);
    }

    fn limits(&self, knob: Knob) -> Limits {
        match knob {
            Knob::Ram => {
                let most = self.memory.total_mb.saturating_sub(SPARE_RAM_MB) / 512 * 512;
                Limits {
                    min: avd::MIN_RAM_MB,
                    max: most.clamp(avd::MIN_RAM_MB, avd::MAX_RAM_MB),
                    step: 512,
                }
            }
            Knob::Storage => {
                let used = avd::used_bytes(&self.settings.root);
                let room = ((self.free_disk + used) / GB) as u32;
                // Creating a device needs a fifth more free space than its size.
                let created = (room * 5 / 6).min(avd::MAX_STORAGE_GB);
                let most = room
                    .saturating_sub(SPARE_DISK_GB)
                    .min(self.capacity.unwrap_or(created));
                Limits {
                    min: avd::MIN_STORAGE_GB,
                    max: most.max(avd::MIN_STORAGE_GB),
                    step: 4,
                }
            }
            Knob::Cores => Limits {
                min: 2.min(self.threads),
                max: self.threads,
                step: 1,
            },
        }
    }

    fn value(&mut self, knob: Knob) -> &mut u32 {
        match knob {
            Knob::Ram => &mut self.settings.ram_mb,
            Knob::Storage => &mut self.settings.storage_gb,
            Knob::Cores => &mut self.settings.cores,
        }
    }

    /// Brings saved settings within what this PC can give.
    fn fit_settings(&mut self) {
        for knob in [Knob::Ram, Knob::Storage, Knob::Cores] {
            let limits = self.limits(knob);
            let value = self.value(knob);
            *value = (*value).clamp(limits.min, limits.max);
        }
    }

    fn save(&mut self) {
        if let Err(error) = self.settings.save(&self.file) {
            self.fail(error);
        }
    }

    fn fail(&mut self, error: anyhow::Error) {
        self.notice = Some((format!("{error:#}").into(), ERROR));
    }

    fn inform(&mut self, text: impl Into<SharedString>) {
        self.notice = Some((text.into(), MUTED));
    }

    /// Whether settings changed since the running Android was started.
    fn changes_pending(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            // Storage changes right away, and the games list isn't a setting.
            *active
                != Settings {
                    games: active.games.clone(),
                    storage_gb: active.storage_gb,
                    ..self.settings.clone()
                }
        })
    }

    // ---- Background work ----

    /// Runs `work` off the interface thread, then hands its result to `done`.
    fn background<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let task = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                done(this, result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Follows Android's state for as long as the window is open.
    fn watch(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut round = 0u32;
            loop {
                let Ok((root, phase, installing)) = this.update(cx, |this, _| {
                    let root = this.settings.root.clone();
                    (root, this.phase, this.progress.is_some())
                }) else {
                    return;
                };
                let list_games = round.is_multiple_of(5);
                let probe = cx.background_executor().spawn(async move {
                    let running = engine::running();
                    let booted = match phase {
                        Phase::On => running,
                        Phase::Starting => running && engine::booted(&root),
                        Phase::Off | Phase::Stopping => false,
                    };
                    let games = (booted && (list_games || phase == Phase::Starting))
                        .then(|| engine::games(&root).ok())
                        .flatten();
                    Probe {
                        running,
                        booted,
                        games,
                    }
                });
                let probe = probe.await;
                if this.update(cx, |this, cx| this.apply(phase, probe, cx)).is_err() {
                    return;
                }
                round = round.wrapping_add(1);
                let pause = if installing { 300 } else { 2000 };
                cx.background_executor()
                    .timer(Duration::from_millis(pause))
                    .await;
            }
        })
        .detach();
    }

    fn apply(&mut self, probed_in: Phase, probe: Probe, cx: &mut Context<Self>) {
        if self.dragging.is_none() {
            self.refresh_host();
        }
        cx.notify();
        // The phase moved on while the check was running, so it is out of date.
        if probed_in != self.phase || self.preparing {
            return;
        }
        if let Some(games) = probe.games
            && games != self.settings.games
        {
            self.settings.games = games;
            self.save();
        }
        let exited = match &mut self.child {
            Some(child) => !matches!(child.try_wait(), Ok(None)),
            None => true,
        };
        match self.phase {
            Phase::Off if probe.running => {
                self.phase = Phase::Starting;
                self.since = Instant::now();
            }
            Phase::Starting if probe.booted => {
                self.phase = Phase::On;
                self.notice = None;
                self.apply_storage(cx);
                if let Some(game) = self.play_next.take() {
                    self.play(Some(game), cx);
                }
            }
            Phase::Starting if exited && !probe.running => {
                let reason = engine::failure_reason(&self.settings.root)
                    .unwrap_or_else(|| "The engine closed unexpectedly.".into());
                self.turned_off(cx);
                self.fail(anyhow::anyhow!("Android didn't start. {reason}"));
            }
            Phase::On | Phase::Stopping if !probe.running && exited => self.turned_off(cx),
            _ => {}
        }
    }

    fn turned_off(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Off;
        self.child = None;
        self.active = None;
        self.play_next = None;
        self.notice = None;
        let root = self.settings.root.clone();
        self.background(cx, move || engine::stop_adb_server(&root), |_, (), _| {});
    }

    // ---- Actions ----

    fn fetch_catalog(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        self.background(cx, Catalog::fetch, |this, result, _| match result {
            Ok(catalog) => this.catalog = Some(catalog),
            Err(error) => this.fail(error),
        });
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(catalog) = &self.catalog else { return };
        let packages = catalog.missing(&self.settings.root);
        let progress = Arc::new(Progress::default());
        self.progress = Some(progress.clone());
        self.notice = None;
        self.save();
        let root = self.settings.root.clone();
        self.background(
            cx,
            move || sdk::install(&root, &packages, &progress),
            |this, result, _| {
                let paused = this.progress.take().is_some_and(|p| p.cancelled());
                this.refresh_host();
                this.fit_settings();
                match result {
                    Ok(()) => this.inform("Android is ready."),
                    Err(_) if paused => this.inform("Paused. Your download is kept."),
                    Err(error) => this.fail(error),
                }
            },
        );
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| {
                let existing = sdk::installed(&folder) || folder.ends_with("RojanLauncher");
                this.settings.root = if existing {
                    folder
                } else {
                    folder.join("RojanLauncher")
                };
                this.refresh_host();
                this.fit_settings();
                this.save();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn enable_virtualization(&mut self, cx: &mut Context<Self>) {
        self.background(cx, host::enable_hypervisor, |this, result, _| match result {
            Ok(()) => this.restart_needed = true,
            Err(error) => this.fail(error),
        });
    }

    /// Starts a game, starting Android first when needed. `None` only starts Android.
    fn play(&mut self, game: Option<String>, cx: &mut Context<Self>) {
        match self.phase {
            Phase::On => {
                let Some(game) = game else { return };
                let root = self.settings.root.clone();
                self.inform(format!("Starting {}…", engine::game_name(&game)));
                self.background(
                    cx,
                    move || engine::launch(&root, &game),
                    |this, result: Result<()>, _| match result {
                        Ok(()) => this.notice = None,
                        Err(error) => this.fail(error),
                    },
                );
            }
            Phase::Starting => self.play_next = game,
            Phase::Stopping => {}
            Phase::Off => {
                self.play_next = game;
                self.start(cx);
            }
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Starting;
        self.since = Instant::now();
        self.preparing = true;
        self.notice = None;
        if self.capacity.is_none() {
            self.settings.capacity_gb = self.limits(Knob::Storage).max;
        }
        self.active = Some(self.settings.clone());
        let settings = self.settings.clone();
        self.background(
            cx,
            move || engine::start(&settings, &[]),
            |this, result, _| {
                this.preparing = false;
                match result {
                    Ok(child) => this.child = Some(child),
                    Err(error) => {
                        this.phase = Phase::Off;
                        this.active = None;
                        this.play_next = None;
                        this.fail(error);
                    }
                }
            },
        );
    }

    /// Gives Android the chosen amount of storage, if it is running.
    fn apply_storage(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::On {
            return;
        }
        let root = self.settings.root.clone();
        let gb = self.settings.storage_gb;
        self.background(cx, move || engine::set_storage(&root, gb), |this, result, _| {
            if let Err(error) = result {
                this.fail(error);
            }
        });
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Stopping;
        self.since = Instant::now();
        let root = self.settings.root.clone();
        self.background(cx, move || engine::stop(&root), |this, result, _| {
            if let Err(error) = result {
                this.phase = Phase::On;
                this.fail(error);
            }
        });
    }

    fn open_play_store(&mut self, cx: &mut Context<Self>) {
        let root = self.settings.root.clone();
        self.background(cx, move || engine::open_play_store(&root), |this, result, _| {
            if let Err(error) = result {
                this.fail(error);
            }
        });
    }

    fn choose_apks(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Install".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                this.update(cx, |this, cx| this.install_apks(paths, cx)).ok();
            }
        })
        .detach();
    }

    fn install_apks(&mut self, mut files: Vec<PathBuf>, cx: &mut Context<Self>) {
        files.retain(|file| file.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk")));
        cx.notify();
        if self.phase != Phase::On {
            self.inform("Start Android first, then install the APK.");
            return;
        }
        if files.is_empty() {
            self.inform("Only .apk files can be installed.");
            return;
        }
        if self.installing_apk {
            return;
        }
        self.installing_apk = true;
        self.inform("Installing…");
        let root = self.settings.root.clone();
        self.background(
            cx,
            move || -> Result<Vec<String>> {
                for file in &files {
                    engine::install_apk(&root, file)?;
                }
                engine::games(&root)
            },
            |this, result, _| {
                this.installing_apk = false;
                match result {
                    Ok(games) => {
                        this.settings.games = games;
                        this.save();
                        this.inform("Installed.");
                    }
                    Err(error) => this.fail(error),
                }
            },
        );
    }

    fn erase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            "Erase Android?",
            Some(
                "This deletes every game, save and account inside Android, and frees their disk \
                 space.",
            ),
            &["Erase", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                if this.phase != Phase::Off {
                    return;
                }
                let root = this.settings.root.clone();
                this.background(cx, move || avd::erase(&root), |this, result, _| {
                    this.refresh_host();
                    match result {
                        Ok(()) => {
                            this.settings.games.clear();
                            this.save();
                            this.inform("Android was erased.");
                        }
                        Err(error) => this.fail(error),
                    }
                });
            })
            .ok();
        })
        .detach();
    }

    fn slide(&mut self, knob: Knob, x: Pixels, cx: &mut Context<Self>) {
        let track = self.tracks[knob as usize].get();
        let value = self.limits(knob).at((x - track.origin.x) / track.size.width);
        *self.value(knob) = value;
        cx.notify();
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(knob) = self.dragging.take() else { return };
        self.save();
        if knob == Knob::Storage {
            self.apply_storage(cx);
        }
    }

    // ---- View ----

    fn header(&self) -> Div {
        let (dot, state) = match self.phase {
            _ if !self.installed => (MUTED, "Not installed"),
            Phase::Off => (MUTED, "Off"),
            Phase::Starting => (WARNING, "Starting"),
            Phase::On => (ACCENT, "Running"),
            Phase::Stopping => (WARNING, "Shutting down"),
        };
        row()
            .justify_between()
            .px_6()
            .pt_5()
            .pb_4()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("RojanLauncher"),
            )
            .child(
                row()
                    .gap_2()
                    .text_color(rgb(MUTED))
                    .child(div().size(px(8.)).rounded_full().bg(rgb(dot)))
                    .child(state),
            )
    }

    fn virtualization_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let banner = |text: &'static str| {
            row()
                .mx_6()
                .mb_4()
                .px_4()
                .py_3()
                .gap_4()
                .rounded_lg()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(WARNING))
                .child(div().flex_1().min_w_0().child(text))
        };
        match self.virtualization {
            Virtualization::Ready => None,
            _ if self.restart_needed => {
                Some(banner("Virtualization is on. Restart your PC to finish."))
            }
            Virtualization::FirmwareOff => Some(banner(
                "Virtualization is turned off in your PC's BIOS. Turn on Intel VT-x or AMD SVM \
                 there, or Android can't start.",
            )),
            Virtualization::FeatureOff => Some(
                banner("Android needs Windows' virtualization feature. Turning it on takes one restart.")
                    .child(
                        button("virtualization", "Turn on", true)
                            .on_click(cx.listener(|this, _, _, cx| this.enable_virtualization(cx))),
                    ),
            ),
        }
    }

    fn setup(&self, cx: &mut Context<Self>) -> Div {
        let packages = self.catalog.as_ref().map(|c| c.missing(&self.settings.root));
        let total: u64 = packages.iter().flatten().map(|package| package.size).sum();
        let roomy = self.free_disk > sdk::INSTALL_BYTES;

        let location = row()
            .gap_4()
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(self.settings.root.display().to_string()))
                    .child(
                        div()
                            .text_color(rgb(if roomy { MUTED } else { ERROR }))
                            .child(format!(
                                "{:.0} GB free. Installing needs {} GB.",
                                self.free_disk as f64 / GB as f64,
                                sdk::INSTALL_BYTES / GB
                            )),
                    ),
            )
            .when(self.progress.is_none(), |row| {
                row.child(
                    button("folder", "Change folder", false)
                        .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
                )
            });

        let body = if let Some(progress) = &self.progress {
            let done = progress.downloaded();
            let fraction = done as f32 / total.max(1) as f32;
            let text = if done >= total && progress.unpacking() {
                "Unpacking. This takes a few minutes.".to_owned()
            } else {
                format!("Downloading: {} of {} MB", done >> 20, total >> 20)
            };
            column()
                .gap_3()
                .child(text)
                .child(meter(fraction))
                .child(
                    row().child(
                        button("pause", "Pause", false).on_click(cx.listener(|this, _, _, _| {
                            if let Some(progress) = &this.progress {
                                progress.cancel();
                            }
                        })),
                    ),
                )
        } else if let Some(catalog) = &self.catalog {
            let licenses = catalog.licenses.iter().map(|license| {
                div()
                    .pb_4()
                    .child(SharedString::from(license.text.clone()))
            });
            column()
                .flex_1()
                .min_h_0()
                .gap_4()
                .child(
                    div()
                        .id("licenses")
                        .flex_1()
                        .min_h_0()
                        .p_4()
                        .rounded_lg()
                        .bg(rgb(BACKGROUND))
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .overflow_y_scroll()
                        .children(licenses),
                )
                .child(
                    row()
                        .gap_4()
                        .child(if roomy {
                            button("install", "Accept and install", true)
                                .on_click(cx.listener(|this, _, _, cx| this.install(cx)))
                        } else {
                            button("install", "Accept and install", false).opacity(0.5)
                        })
                        .child(
                            div()
                                .text_color(rgb(MUTED))
                                .child(format!("Downloads {} MB", total >> 20)),
                        ),
                )
        } else if self.notice.is_some() {
            row().child(
                button("retry", "Try again", true)
                    .on_click(cx.listener(|this, _, _, cx| this.fetch_catalog(cx))),
            )
        } else {
            div()
                .text_color(rgb(MUTED))
                .child("Checking what to download…")
        };

        div().flex_1().min_h_0().flex().px_6().pb_6().child(
            panel()
                .flex_1()
                .min_h_0()
                .gap_4()
                .child(title("Install Android"))
                .child(
                    "Google's Android 11 engine with the Play Store. Games you install later \
                     are kept in the same folder.",
                )
                .child(location)
                .child(body),
        )
    }

    fn home(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .gap_4()
            .px_6()
            .pb_6()
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .gap_4()
                    .child(self.power(cx))
                    .child(self.games(cx)),
            )
            .child(self.resources(cx))
    }

    fn power(&self, cx: &mut Context<Self>) -> Div {
        let (heading, detail) = match self.phase {
            Phase::Off => (
                "Ready to play".to_owned(),
                format!(
                    "{} RAM, {} GB storage, {} CPU threads",
                    ram_text(self.settings.ram_mb),
                    self.settings.storage_gb,
                    self.settings.cores
                ),
            ),
            Phase::Starting => (
                match &self.play_next {
                    Some(game) => format!("Getting {} ready", engine::game_name(game)),
                    None => "Starting Android".to_owned(),
                },
                format!(
                    "{} seconds. The first start takes a few minutes.",
                    self.since.elapsed().as_secs()
                ),
            ),
            Phase::On if self.changes_pending() => (
                "Android is running".to_owned(),
                "Stop and start Android to apply your changes.".to_owned(),
            ),
            Phase::On => (
                "Android is running".to_owned(),
                "Pick a game, or use the Android window.".to_owned(),
            ),
            Phase::Stopping => (
                "Shutting down".to_owned(),
                "Saving Android's state.".to_owned(),
            ),
        };
        let action = match self.phase {
            Phase::Off => Some(
                button("start", "Start Android", true)
                    .on_click(cx.listener(|this, _, _, cx| this.play(None, cx))),
            ),
            Phase::On => Some(
                button("stop", "Stop", false).on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            ),
            Phase::Starting | Phase::Stopping => None,
        };
        panel().child(
            row()
                .gap_4()
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(title(heading))
                        .child(div().text_color(rgb(MUTED)).child(detail)),
                )
                .children(action),
        )
    }

    fn games(&self, cx: &mut Context<Self>) -> Div {
        let on = self.phase == Phase::On;
        let list = self.settings.games.iter().enumerate().map(|(index, package)| {
            let game = package.clone();
            row()
                .id(("game", index))
                .px_3()
                .py_2()
                .gap_3()
                .rounded_md()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(RAISED)))
                .on_click(cx.listener(move |this, _, _, cx| this.play(Some(game.clone()), cx)))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(engine::game_name(package)))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(package.clone()),
                        ),
                )
                .child(div().text_color(rgb(ACCENT)).child("Play"))
        });
        panel()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .child(title("Games"))
                    .when(on, |header| {
                        header.child(
                            row()
                                .gap_2()
                                .child(
                                    button("apk", "Install APK", false)
                                        .on_click(cx.listener(|this, _, _, cx| this.choose_apks(cx))),
                                )
                                .child(button("store", "Play Store", false).on_click(
                                    cx.listener(|this, _, _, cx| this.open_play_store(cx)),
                                )),
                        )
                    }),
            )
            .child(if self.settings.games.is_empty() {
                div()
                    .text_color(rgb(MUTED))
                    .child(if on {
                        "Install a game from the Play Store, or drop an APK file here."
                    } else {
                        "Start Android to install your first game."
                    })
                    .into_any_element()
            } else {
                div()
                    .id("games")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(list)
                    .into_any_element()
            })
    }

    fn resources(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let settings = &self.settings;
        let short_on_ram = self.phase == Phase::Off && settings.ram_mb > self.memory.free_mb;
        let ram_hint = format!(
            "{} of {} is free right now",
            ram_text(self.memory.free_mb),
            ram_text(self.memory.total_mb)
        );
        let storage_hint = match self.phase {
            Phase::On => "Changes right away. Your games are kept.",
            _ => "Grow or shrink it any time. Your games are kept.",
        };
        let threads_hint = format!("This PC has {}. Leave a few for Windows.", self.threads);
        let screens = Screen::ALL.map(|screen| (screen.label().to_owned(), screen));
        let rates = [60, 90, 120].map(|rate| (format!("{rate} Hz"), rate));

        panel()
            .id("resources")
            .w(px(360.))
            .flex_none()
            .gap_5()
            .overflow_y_scroll()
            .child(title("Resources"))
            .child(self.slider(
                Knob::Ram,
                "RAM",
                ram_text(settings.ram_mb),
                settings.ram_mb,
                ram_hint,
                short_on_ram,
                cx,
            ))
            .child(self.slider(
                Knob::Storage,
                "Storage",
                format!("{} GB", settings.storage_gb),
                settings.storage_gb,
                storage_hint.to_owned(),
                false,
                cx,
            ))
            .child(self.slider(
                Knob::Cores,
                "CPU threads",
                settings.cores.to_string(),
                settings.cores,
                threads_hint,
                false,
                cx,
            ))
            .child(choices("Screen", &screens, settings.screen, cx, |settings, screen| {
                settings.screen = screen
            }))
            .child(choices("Refresh rate", &rates, settings.refresh_hz, cx, |settings, rate| {
                settings.refresh_hz = rate
            }))
            .child(choices(
                "Quick start",
                &[("On".to_owned(), true), ("Off".to_owned(), false)],
                settings.quick_start,
                cx,
                |settings, on| settings.quick_start = on,
            ))
            .when(self.phase == Phase::Off && self.capacity.is_some(), |panel| {
                panel.child(
                    row().child(
                        button("erase", "Erase Android…", false)
                            .on_click(cx.listener(|this, _, window, cx| this.erase(window, cx))),
                    ),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(
        &self,
        knob: Knob,
        label: &'static str,
        shown: String,
        value: u32,
        hint: String,
        warn: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let bounds = self.tracks[knob as usize].clone();
        let fraction = self.limits(knob).fraction(value);
        column()
            .gap_1()
            .child(
                row()
                    .justify_between()
                    .child(label)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(shown)),
            )
            .child(
                row()
                    .relative()
                    .h(px(24.))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.dragging = Some(knob);
                            this.slide(knob, event.position.x, cx);
                        }),
                    )
                    .child(
                        canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(meter(fraction))
                    .child(
                        div()
                            .absolute()
                            .left(relative(fraction))
                            .ml(px(-8.))
                            .size(px(16.))
                            .rounded_full()
                            .bg(rgb(TEXT)),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(if warn { WARNING } else { MUTED }))
                    .child(hint),
            )
    }
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = if self.installed {
            self.home(cx).into_any_element()
        } else {
            self.setup(cx).into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_sm()
            .font_family("Segoe UI")
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(knob) = this.dragging else { return };
                if event.dragging() {
                    this.slide(knob, event.position.x, cx);
                } else {
                    this.release(cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.release(cx)),
            )
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, _, cx| {
                this.install_apks(dropped.paths().to_vec(), cx);
            }))
            .child(self.header())
            .children(self.virtualization_banner(cx))
            .child(content)
            .children(self.notice.clone().map(|(text, color)| {
                div().px_6().pb_5().text_color(rgb(color)).child(text)
            }))
    }
}

// ---- Building blocks ----

fn row() -> Div {
    div().flex().items_center()
}

fn column() -> Div {
    div().flex().flex_col()
}

fn panel() -> Div {
    column().p_5().rounded_xl().bg(rgb(PANEL))
}

fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

fn button(id: impl Into<ElementId>, label: &'static str, primary: bool) -> Stateful<Div> {
    let (fill, hover, text) = if primary {
        (ACCENT, ACCENT_HOVER, ON_ACCENT)
    } else {
        (RAISED, RAISED_HOVER, TEXT)
    };
    div()
        .id(id)
        .flex_none()
        .px_4()
        .py_2()
        .rounded_md()
        .bg(rgb(fill))
        .text_color(rgb(text))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)))
        .child(label)
}

/// A horizontal bar filled up to `fraction`.
fn meter(fraction: f32) -> Div {
    div()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(rgb(RAISED))
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0., 1.)))
                .rounded_full()
                .bg(rgb(ACCENT)),
        )
}

/// A labelled row of options where one is picked.
fn choices<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: &[(String, T)],
    current: T,
    cx: &mut Context<Launcher>,
    set: fn(&mut Settings, T),
) -> Div {
    let buttons = options.iter().enumerate().map(|(index, (text, value))| {
        let value = *value;
        let picked = value == current;
        div()
            .id((label, index))
            .px_3()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .text_color(rgb(if picked { TEXT } else { MUTED }))
            .when(picked, |option| option.bg(rgb(RAISED_HOVER)))
            .on_click(cx.listener(move |this, _, _, cx| {
                set(&mut this.settings, value);
                this.save();
                cx.notify();
            }))
            .child(text.clone())
    });
    row().justify_between().child(label).child(
        row()
            .p_1()
            .gap_1()
            .rounded_lg()
            .bg(rgb(BACKGROUND))
            .children(buttons),
    )
}

fn ram_text(mb: u32) -> String {
    format!("{:.1} GB", mb as f32 / 1024.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_reach_both_ends_and_stay_on_steps() {
        let limits = Limits {
            min: 2048,
            max: 8192,
            step: 512,
        };
        assert_eq!((limits.at(0.), limits.at(1.)), (2048, 8192));
        assert_eq!((limits.at(-3.), limits.at(9.)), (2048, 8192));
        assert_eq!(limits.at(0.51), 5120);
        assert_eq!(limits.fraction(5120), 0.5);

        // A device that already fills the drive leaves nothing to choose.
        let full = Limits {
            min: 32,
            max: 32,
            step: 4,
        };
        assert_eq!((full.at(0.7), full.fraction(32)), (32, 0.));
    }
}
