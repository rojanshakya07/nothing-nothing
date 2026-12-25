# Android Launcher

A very light Windows app for playing Android games. You decide how much RAM, storage and CPU Android gets.

It is written in Rust with [GPUI](https://gpui.rs) and runs Google's own Android Emulator engine, without Android Studio or Java.

## Install

1. Download `AndroidLauncher.exe` from the [latest release](https://github.com/rojanshakya07/nothing-nothing/releases/latest) and open it. There is no installer.
2. Pick a folder, read Google's license, and choose **Accept and install**. This downloads about 1.8 GB and needs 12 GB of free space.
3. If the app says virtualization is off, choose **Turn on** and restart your PC.
4. Choose **Start Android**, then get games from the Play Store or drop an APK onto the window.

Needs 64-bit Windows 10 or 11 and at least 8 GB of RAM.

## RAM and storage

| Setting | Range | When it applies |
| --- | --- | --- |
| RAM | 2 to 8 GB, always leaving 3 GB for Windows | Next time Android starts |
| Storage | From 8 GB up to what your drive has room for | Next time Android starts |
| CPU threads | 2 up to all of them | Next time Android starts |

Storage can grow without losing games. Making it smaller means erasing Android first, which the app can do for you.

Games that block emulators, usually because of their anti-cheat, won't run.

## Releases

Everything is built by [GitHub Actions](.github/workflows/build.yml), so you don't need Rust on your PC. Every push to `main` is built and tested, including booting Android and changing its RAM and storage.

To publish a release, set `version` in `Cargo.toml` and in the `android-launcher` entry of `Cargo.lock`, then push a matching tag:

```
git tag v0.1.0
git push origin v0.1.0
```
