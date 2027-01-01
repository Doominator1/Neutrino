#!/bin/sh
# Builds Neutrino.apk with the Android SDK's command-line tools alone (no
# Gradle): the native half (crates/client-android) for arm64, the Java app
# compiled against android.jar, dexed, packaged, aligned and signed: with the
# key in $NEUTRINO_KEYSTORE (password in $NEUTRINO_KEYSTORE_PASS) for a release,
# otherwise with the standard debug key (~/.android/debug.keystore, made if
# missing).
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SDK="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
NDK="$SDK/ndk/$(ls "$SDK/ndk" | sort -V | tail -1)"
TOOLS="$SDK/build-tools/$(ls "$SDK/build-tools" | sort -V | tail -1)"
PLATFORM="$SDK/platforms/android-35/android.jar"
BIN="$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin"
OUT="$ROOT/target/android"
APP="$ROOT/apps/android"
JAVA_HOME="${JAVA_HOME:-/Applications/Android Studio.app/Contents/jbr/Contents/Home}"
export JAVA_HOME

CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$BIN/aarch64-linux-android26-clang" \
CC_aarch64_linux_android="$BIN/aarch64-linux-android26-clang" \
AR_aarch64_linux_android="$BIN/llvm-ar" \
  cargo build --release --target aarch64-linux-android -p neutrino-client-android --manifest-path "$ROOT/Cargo.toml"

rm -rf "$OUT"
mkdir -p "$OUT/classes" "$OUT/gen" "$OUT/dex" "$OUT/res/mipmap-xxxhdpi" "$OUT/apk/lib/arm64-v8a"

# The app icon, from the Mac app's.
sips -s format png -z 192 192 "$ROOT/apps/macos/Resources/AppIcon.icns" --out "$OUT/res/mipmap-xxxhdpi/ic_launcher.png" >/dev/null
"$TOOLS/aapt2" compile --dir "$OUT/res" -o "$OUT/icon.zip"
"$TOOLS/aapt2" compile --dir "$APP/res" -o "$OUT/res.zip"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")"
"$TOOLS/aapt2" link -o "$OUT/base.apk" -I "$PLATFORM" --manifest "$APP/AndroidManifest.xml" \
  --version-name "$VERSION" --version-code "$(echo "$VERSION" | awk -F. '{ print $1 * 10000 + $2 * 100 + $3 }')" \
  --min-sdk-version 30 --target-sdk-version 35 --java "$OUT/gen" "$OUT/icon.zip" "$OUT/res.zip"

"$JAVA_HOME/bin/javac" -Xlint:-options -source 11 -target 11 -encoding UTF-8 -classpath "$PLATFORM" \
  -d "$OUT/classes" $(find "$APP/src" "$OUT/gen" -name '*.java')
"$TOOLS/d8" --release --min-api 26 --lib "$PLATFORM" --output "$OUT/dex" $(find "$OUT/classes" -name '*.class')

cp "$OUT/dex/classes.dex" "$OUT/apk/"
"$BIN/llvm-strip" -o "$OUT/apk/lib/arm64-v8a/libneutrino_android.so" \
  "$ROOT/target/aarch64-linux-android/release/libneutrino_android.so"
cp "$OUT/base.apk" "$OUT/unsigned.apk"
(cd "$OUT/apk" && zip -qr "$OUT/unsigned.apk" classes.dex lib)

KEY="${NEUTRINO_KEYSTORE:-$HOME/.android/debug.keystore}"
export KEYPASS="${NEUTRINO_KEYSTORE_PASS:-android}"
if [ ! -f "$KEY" ]; then
  mkdir -p "$HOME/.android"
  "$JAVA_HOME/bin/keytool" -genkeypair -keystore "$KEY" -storepass android -keypass android -alias androiddebugkey \
    -dname "CN=Android Debug,O=Android,C=US" -keyalg RSA -keysize 2048 -validity 10000 >/dev/null
fi
"$TOOLS/zipalign" -f -p 4 "$OUT/unsigned.apk" "$OUT/aligned.apk"
"$TOOLS/apksigner" sign --ks "$KEY" --ks-pass env:KEYPASS --key-pass env:KEYPASS \
  --out "$OUT/Neutrino.apk" "$OUT/aligned.apk"
echo "built $OUT/Neutrino.apk"
