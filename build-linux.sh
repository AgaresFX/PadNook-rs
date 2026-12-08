#!/bin/bash
# Builds PadNook (Rust edition) for Linux and packs the installer for the distro it runs on:
#   Debian, Ubuntu 24.04+, Mint 22   -> dist/padnook-rs_<version>_<arch>.deb   (amd64, arm64)
#   Fedora 41+, openSUSE             -> dist/padnook-rs-<version>-1.<arch>.rpm (x86_64, aarch64)
# Run it on the Linux machine (or a container of the same release).
# Usage: ./build-linux.sh           -> the package for this distro
#        ./build-linux.sh --deps    -> first installs the build dependencies (sudo apt / dnf)
set -euo pipefail
cd "$(dirname "$0")"

if command -v dpkg-deb >/dev/null && command -v apt-get >/dev/null; then
  format=deb
elif command -v dnf >/dev/null; then
  format=rpm
else
  echo "Serve una distro con apt (Debian, Ubuntu, Mint) o dnf (Fedora)." >&2
  exit 1
fi

sudo_cmd=""
[[ $(id -u) -ne 0 ]] && sudo_cmd=sudo

if [[ "${1:-}" == "--deps" ]]; then
  if [[ $format == deb ]]; then
    $sudo_cmd apt-get update
    $sudo_cmd apt-get install -y build-essential pkg-config curl libgtk-3-dev libwebkit2gtk-4.1-dev \
      libayatana-appindicator3-dev libxdo-dev libssl-dev libasound2-dev
  else
    $sudo_cmd dnf install -y gcc gcc-c++ make pkgconf-pkg-config curl git rpm-build gtk3-devel \
      webkit2gtk4.1-devel libayatana-appindicator-gtk3-devel libxdo-devel openssl-devel alsa-lib-devel
  fi
fi

# rust-toolchain.toml pins the Windows toolchain: use this machine's stable toolchain.
export RUSTUP_TOOLCHAIN=stable
cargo build --release

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"

# Files shared by both packages, in the tree they get installed to.
root="$(mktemp -d)/root"
mkdir -p "$root/usr/bin" "$root/usr/share/applications" "$root/usr/share/icons/hicolor/256x256/apps" \
  "$root/usr/lib/udev/rules.d" "$root/usr/lib/modules-load.d"

install -m 755 target/release/padnook "$root/usr/bin/padnook-rs"
install -m 644 assets/padnook-icon.png "$root/usr/share/icons/hicolor/256x256/apps/padnook.png"

cat > "$root/usr/share/applications/padnook-rs.desktop" <<'DESKTOP'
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
cat > "$root/usr/lib/udev/rules.d/70-padnook-uinput.rules" <<'RULES'
KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"
RULES
echo uinput > "$root/usr/lib/modules-load.d/padnook-rs.conf"

# Runs after install and upgrade, in both formats.
postinst='modprobe uinput 2>/dev/null || true
if command -v udevadm >/dev/null; then
  udevadm control --reload-rules || true
  udevadm trigger --subsystem-match=misc --sysname-match=uinput || true
fi'

summary="PadNook - phone or tablet as a macro pad"
description="Turns an iPhone, iPad or Android device on the local network into a
customizable macro pad: apps, keys, media, volume, windows and more."

mkdir -p dist

if [[ $format == deb ]]; then
  arch="$(dpkg --print-architecture)"
  mkdir -p "$root/DEBIAN"
  cat > "$root/DEBIAN/control" <<CONTROL
Package: padnook-rs
Version: ${version}
Architecture: ${arch}
Maintainer: PadNook <noreply@padnook.app>
Depends: libgtk-3-0t64 | libgtk-3-0, libwebkit2gtk-4.1-0, libayatana-appindicator3-1, libxdo3, libasound2t64 | libasound2, pulseaudio-utils
Recommends: gnome-shell-extension-prefs, ddcutil
Section: utils
Priority: optional
Description: ${summary}
$(sed 's/^/ /' <<<"$description")
CONTROL
  printf '#!/bin/sh\nset -e\n%s\n' "$postinst" > "$root/DEBIAN/postinst"
  chmod 755 "$root/DEBIAN/postinst"

  out="dist/padnook-rs_${version}_${arch}.deb"
  dpkg-deb --build --root-owner-group "$root" "$out"
else
  arch="$(uname -m)"
  top="$(mktemp -d)"
  mkdir -p "$top"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}
  cat > "$top/SPECS/padnook-rs.spec" <<SPEC
%global debug_package %{nil}
Name:           padnook-rs
Version:        ${version}
Release:        1
Summary:        ${summary}
License:        MIT
URL:            https://github.com/AgaresFX/PadNook-rs
Requires:       gtk3, webkit2gtk4.1, libayatana-appindicator-gtk3, libxdo, alsa-lib, pulseaudio-utils
Recommends:     ddcutil

%description
${description}

%install
cp -a ${root}/. %{buildroot}/

%post
${postinst}

%files
/usr/bin/padnook-rs
/usr/share/applications/padnook-rs.desktop
/usr/share/icons/hicolor/256x256/apps/padnook.png
/usr/lib/udev/rules.d/70-padnook-uinput.rules
/usr/lib/modules-load.d/padnook-rs.conf
SPEC
  rpmbuild -bb --define "_topdir $top" "$top/SPECS/padnook-rs.spec"
  out="dist/padnook-rs-${version}-1.${arch}.rpm"
  cp "$top/RPMS/$arch/padnook-rs-${version}-1.${arch}.rpm" "$out"
fi

echo "OK -> $out"
