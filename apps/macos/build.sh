#!/bin/sh
# Builds Neutrino.app: the Rust client core as a static library, linked into
# the Swift app with swiftc (no Xcode project needed; Metal shaders compile at
# runtime, so the Command Line Tools are enough).
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="$ROOT/target/macos"
APP="$OUT/Neutrino.app"

cargo build --release -p neutrino-client-core --manifest-path "$ROOT/Cargo.toml"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$ROOT/apps/macos/Info.plist" "$APP/Contents/Info.plist"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")"
plutil -insert CFBundleShortVersionString -string "$VERSION" "$APP/Contents/Info.plist"
plutil -insert CFBundleVersion -string "$VERSION" "$APP/Contents/Info.plist"
# Icons are drawn by tools/icon/main.swift.
cp "$ROOT"/apps/macos/Resources/* "$APP/Contents/Resources/"

clang -O2 -target arm64-apple-macos14 "$ROOT/apps/macos/Helper/awdl.c" -o "$APP/Contents/Resources/awdl"

swiftc -O -parse-as-library \
  -target arm64-apple-macos14 \
  -import-objc-header "$ROOT/crates/client-core/include/neutrino.h" \
  "$ROOT"/apps/macos/Neutrino/*.swift \
  -L "$ROOT/target/release" -lneutrino_client_core -liconv \
  -framework AppKit -framework Metal -framework QuartzCore \
  -framework VideoToolbox -framework CoreMedia -framework CoreVideo \
  -framework GameController -framework IOKit -framework ApplicationServices \
  -framework AVFoundation -framework AudioToolbox \
  -o "$APP/Contents/MacOS/Neutrino"

# Stable signing identity, so macOS keeps Accessibility / Input Monitoring
# grants across rebuilds (an ad-hoc signature changes with every build). It
# lives in its own keychain next to this script, never the login keychain.
SIGN="$ROOT/apps/macos/.signing"
KC="$SIGN/neutrino.keychain-db"
KCPASS=neutrino-dev
if [ ! -f "$KC" ]; then
  mkdir -p "$SIGN"
  openssl req -x509 -newkey rsa:2048 -nodes -days 7300 \
    -keyout "$SIGN/key.pem" -out "$SIGN/cert.pem" -subj "/CN=Neutrino Dev" \
    -addext "keyUsage=critical,digitalSignature" -addext "extendedKeyUsage=critical,codeSigning" 2>/dev/null
  # -legacy: the macOS keychain only imports the older PKCS#12 encryption.
  openssl pkcs12 -export -legacy -inkey "$SIGN/key.pem" -in "$SIGN/cert.pem" \
    -out "$SIGN/id.p12" -passout pass:$KCPASS
  security create-keychain -p $KCPASS "$KC"
  security set-keychain-settings "$KC"
  security unlock-keychain -p $KCPASS "$KC"
  security import "$SIGN/id.p12" -k "$KC" -P $KCPASS -T /usr/bin/codesign >/dev/null
  security set-key-partition-list -S apple-tool:,apple: -s -k $KCPASS "$KC" >/dev/null
  rm -f "$SIGN/key.pem" "$SIGN/id.p12"
fi
security unlock-keychain -p $KCPASS "$KC"
codesign --force --keychain "$KC" --sign "Neutrino Dev" "$APP"
echo "built $APP"
