#!/bin/bash
# Builds PadNook (Rust edition) for Linux and packs a .deb for Ubuntu 24.04+ / Debian 13 / Mint 22.
# Run it on the Linux machine (or a container of the same release).
# Usage: ./build-linux.sh           -> dist/padnook-rs_<version>_<arch>.deb
#        ./build-linux.sh --deps    -> first installs the build dependencies (sudo apt)
set -euo pipefail
cd "$(dirname "$0")"

if [[ "${1:-}" == "--deps" ]]; then
  sudo apt-get update
  sudo apt-get install -y build-essential pkg-config curl libgtk-3-dev libwebkit2gtk-4.1-dev \
    libayatana-appindicator3-dev libxdo-dev libssl-dev libasound2-dev
fi

# rust-toolchain.toml pins the Windows toolchain: use this machine's stable toolchain.
export RUSTUP_TOOLCHAIN=stable
cargo build --release

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
arch="$(dpkg --print-architecture)"
pkg="$(mktemp -d)/padnook-rs"
mkdir -p "$pkg/DEBIAN" "$pkg/usr/bin" "$pkg/usr/share/applications" "$pkg/usr/share/icons/hicolor/256x256/apps" \
  "$pkg/usr/lib/udev/rules.d" "$pkg/usr/lib/modules-load.d"

install -m 755 target/release/padnook "$pkg/usr/bin/padnook-rs"
install -m 644 assets/padnook-icon.png "$pkg/usr/share/icons/hicolor/256x256/apps/padnook.png"

cat > "$pkg/usr/share/applications/padnook-rs.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=PadNook
Comment=Usa il telefono o il tablet come pulsantiera per il computer
Comment[en]=Use your phone or tablet as a macro pad for the computer
Exec=padnook-rs
Icon=padnook
Terminal=false
Categories=Utility;
StartupNotify=false
DESKTOP

# Keys and mouse on Wayland desktops other than GNOME: the logged-in user may use /dev/uinput.
cat > "$pkg/usr/lib/udev/rules.d/70-padnook-uinput.rules" <<'RULES'
KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"
RULES
echo uinput > "$pkg/usr/lib/modules-load.d/padnook-rs.conf"

cat > "$pkg/DEBIAN/control" <<CONTROL
Package: padnook-rs
Version: ${version}
Architecture: ${arch}
Maintainer: PadNook <noreply@padnook.app>
Depends: libgtk-3-0t64 | libgtk-3-0, libwebkit2gtk-4.1-0, libayatana-appindicator3-1, libxdo3, libasound2t64 | libasound2, pulseaudio-utils
Recommends: gnome-shell-extension-prefs, ddcutil
Section: utils
Priority: optional
Description: PadNook - phone or tablet as a macro pad
 Turns an iPhone, iPad or Android device on the local network into a
 customizable macro pad: apps, keys, media, volume, windows and more.
CONTROL

cat > "$pkg/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
modprobe uinput 2>/dev/null || true
if command -v udevadm >/dev/null; then
  udevadm control --reload-rules || true
  udevadm trigger --subsystem-match=misc --sysname-match=uinput || true
fi
POSTINST
chmod 755 "$pkg/DEBIAN/postinst"

mkdir -p dist
out="dist/padnook-rs_${version}_${arch}.deb"
dpkg-deb --build --root-owner-group "$pkg" "$out"
echo "OK -> $out"
