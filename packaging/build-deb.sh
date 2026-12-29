#!/bin/sh
# Builds target/voxel_VERSION_amd64.deb. Needs Rust and libgtk-3-dev.
set -e
cd "$(dirname "$0")/.."
# Keeps the folders of this computer out of the program.
export RUSTFLAGS="--remap-path-prefix=$HOME=/build"
cargo build --release --locked
version=$(target/release/voxel --version | cut -d' ' -f2)
arch=$(dpkg --print-architecture)
# The newest C library function in use decides which systems the package fits.
libc=$(objdump -T target/release/voxel | grep -o 'GLIBC_[0-9.]*' | cut -d_ -f2 | sort -V | tail -1)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"
install -Dm755 target/release/voxel "$root/usr/bin/voxel"
install -Dm644 assets/Inter.ttf "$root/usr/share/voxel/Inter.ttf"
install -Dm644 assets/app.svg "$root/usr/share/icons/hicolor/scalable/apps/voxel.svg"
install -Dm644 packaging/voxel.desktop "$root/usr/share/applications/voxel.desktop"
install -Dm644 packaging/io.github.voxel.admin.policy "$root/usr/share/polkit-1/actions/io.github.voxel.admin.policy"
install -Dm644 packaging/copyright "$root/usr/share/doc/voxel/copyright"
install -Dm644 licenses/OFL-1.1.txt "$root/usr/share/doc/voxel/OFL-1.1.txt"
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<END
Package: voxel
Version: $version
Architecture: $arch
Maintainer: Voxel authors <noreply@github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: libc6 (>= $libc), libgcc-s1, libgtk-3-0t64 | libgtk-3-0 (>= 3.24), libfontconfig1, libarchive13t64 | libarchive13
Recommends: pkexec | policykit-1, gvfs, gvfs-backends, udisks2, ffmpeg, poppler-utils, xdg-utils, libvte-2.91-0, gstreamer1.0-gtk3, gstreamer1.0-plugins-good
Suggests: git, gstreamer1.0-libav, gnome-bluetooth-sendto | blueman
Section: utils
Priority: optional
Homepage: https://github.com/Pruthviraj36/voxel
Description: Fast file manager in the style of Blender's file browser
 Voxel has list, column and thumbnail views with previews, tabs, a split view,
 undo, trash, archives, batch rename, search and network folders. It also has
 stars, coloured labels, folder sizes, a finder for duplicate files, scripts,
 a terminal panel, Git status and folder synchronization.
END
deb="target/voxel_${version}_$arch.deb"
dpkg-deb --root-owner-group --build "$root" "$deb"
echo "Built $deb"
