# RojanLauncher

A very light Windows app for playing Android games. You decide how much RAM, storage and CPU Android gets.

It is written in Rust with [GPUI](https://gpui.rs) and runs Google's own Android Emulator engine, without Android Studio or Java.

## Install

1. Download `RojanLauncher.exe` from the [latest release](https://github.com/rojanshakya07/nothing-nothing/releases/latest) and open it. There is no installer.
2. Pick a folder, read Google's license, and choose **Accept and install**. This downloads about 1.8 GB and needs 12 GB of free space.
3. If the app says virtualization is off, choose **Turn on** and restart your PC.
4. Choose **Start Android**, then get games from the Play Store or drop an APK onto the window.

Needs 64-bit Windows 10 or 11 and at least 8 GB of RAM.

## RAM and storage

| Setting | Range | When it applies |
| --- | --- | --- |
| Storage | From 8 GB up to what your drive has room for, at most 128 GB | Right away |
| RAM | 2 to 8 GB, always leaving 3 GB for Windows | Next time Android starts |
| CPU threads | 2 up to all of them | Next time Android starts |

Storage can grow or shrink without losing games, but not below what they already use. It is a limit: your drive only fills up as you install games.

## Install a game from an APK

1. Choose **Start Android** and wait until it is running.
2. Drop the `.apk` file onto the launcher window, or choose **Install APK**.
3. Click the game in the **Games** list to play it.

Games that come as `.xapk` or `.apks` files aren't supported. Get those from the Play Store.

Games that block emulators, usually because of their anti-cheat, won't run.

## Releases

Everything is built by [GitHub Actions](.github/workflows/build.yml), so you don't need Rust on your PC. Every push to `main` is built and tested, including booting Android and changing its RAM and storage. If it all passes, it is published as a new release.

Releases are numbered from the version in `Cargo.toml` plus the number of the run, such as `v0.1.7`.
