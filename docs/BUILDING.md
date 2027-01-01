# Building

Everything needs [Rust](https://rustup.rs).

## Windows host

You also need:
- Visual Studio Build Tools with "Desktop development with C++"
- The NuGet package [Microsoft.Windows.WDK.x64](https://www.nuget.org/packages/Microsoft.Windows.WDK.x64), unpacked anywhere

```bash
cargo build --release -p neutrino-host -p neutrino-camera
```

```bash
powershell -ExecutionPolicy Bypass -File driver\build.ps1 -Wdk <the unpacked package>
```

Then pack them into the installer, `target\release\NeutrinoSetup.exe`. That one file is all another PC needs.

```bash
cargo build --release -p neutrino-setup
```

## Mac

Needs Xcode's Command Line Tools. This makes `target/macos/Neutrino.app`.

```bash
apps/macos/build.sh
```

## Android

Needs the Android SDK (build-tools, platform 35, NDK). This makes `target/android/Neutrino.apk`.

```bash
rustup target add aarch64-linux-android
```

```bash
apps/android/build.sh
```

It's signed with a debug key, unless `NEUTRINO_KEYSTORE` and `NEUTRINO_KEYSTORE_PASS` name another.

## Tests

```bash
cargo test --workspace --exclude neutrino-setup
```

To try the transport without a second machine:

```bash
cargo run --release -p neutrino-loopback -- --loss 2 --burst 3 --delay 20
```

## Release

The version is in `Cargo.toml`. The apps update themselves from the latest GitHub release, so tag it `v` and the version, and attach `NeutrinoSetup.exe`, `Neutrino.apk` and `Neutrino.app` zipped as `Neutrino-macOS.zip`. The Mac and Android apps only take an update signed with the same key as themselves.
