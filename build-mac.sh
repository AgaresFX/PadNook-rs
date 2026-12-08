#!/bin/bash
# Builds PadNook (Rust edition) for macOS 12+: a universal PadNook-rs.app (Apple Silicon + Intel),
# ad-hoc signed, packed in a disk image to drag into Applications. Run it on a Mac with Xcode
# Command Line Tools and rustup.
# Usage: ./build-mac.sh            -> dist/PadNook-rs-mac.dmg
#        ./build-mac.sh --native   -> only this Mac's architecture (faster)
set -euo pipefail
cd "$(dirname "$0")"

# rust-toolchain.toml pins the Windows toolchain: use the Mac's own stable toolchain.
export RUSTUP_TOOLCHAIN=stable
export MACOSX_DEPLOYMENT_TARGET=12.0

if [[ "${1:-}" == "--native" ]]; then
  targets=("$(rustc -vV | sed -n 's/^host: //p')")
else
  targets=(aarch64-apple-darwin x86_64-apple-darwin)
fi
for t in "${targets[@]}"; do
  rustup target add "$t" >/dev/null
  cargo build --release --target "$t"
done

app="dist/PadNook-rs.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
bins=()
for t in "${targets[@]}"; do bins+=("target/$t/release/padnook"); done
lipo -create "${bins[@]}" -output "$app/Contents/MacOS/padnook"
chmod 755 "$app/Contents/MacOS/padnook"

# App icon from the PNG.
iconset="$(mktemp -d)/PadNook.iconset"
mkdir -p "$iconset"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/padnook-icon.png --out "$iconset/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/padnook-icon.png --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/PadNook.icns"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>PadNook</string>
  <key>CFBundleDisplayName</key><string>PadNook</string>
  <key>CFBundleIdentifier</key><string>app.padnook.rs</string>
  <key>CFBundleExecutable</key><string>padnook</string>
  <key>CFBundleIconFile</key><string>PadNook</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>PadNook usa System Events per spegnere, riavviare e chiudere la sessione dai tasti.</string>
  <key>NSLocalNetworkUsageDescription</key><string>PadNook riceve i comandi dall'iPhone o dall'iPad sulla rete locale.</string>
</dict>
</plist>
PLIST

# Ad-hoc signature: enough to run locally (right click → Open the first time).
codesign --force --deep --sign - "$app"

# Disk image: the app next to a link to Applications, so installing is one drag.
stage="$(mktemp -d)/PadNook"
mkdir -p "$stage"
ditto "$app" "$stage/PadNook-rs.app"
ln -s /Applications "$stage/Applications"
dmg="dist/PadNook-rs-mac.dmg"
rm -f "$dmg"
hdiutil create -volname "PadNook" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg"
echo "OK -> $dmg"
