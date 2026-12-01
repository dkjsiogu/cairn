#!/usr/bin/env bash
# Build the Cairn server edition Debian package.
# Usage: scripts/build-server-deb.sh
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

cargo_bin=${CARGO:-$(command -v cargo || true)}
if [ -z "$cargo_bin" ]; then cargo_bin="$HOME/.cargo/bin/cargo"; fi
cc_bin=${CC:-cc}

version=$(awk -F'"' '/^version = /{print $2; exit}' Cargo.toml)
arch=$(dpkg --print-architecture)
package="cairn-server"
app="io.github.dkjsiogu.cairn-server"
out_dir="$root/dist"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

# Same glibc workaround as scripts/build-deb.sh.
compat_dir="$root/target/deb-compat"
compat_obj="$compat_dir/atan2f_compat.o"
mkdir -p "$compat_dir"
"$cc_bin" -O2 -fPIC -c packaging/linux/atan2f_compat.c -o "$compat_obj"

echo "==> building server edition (release)"
RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=$compat_obj -C link-arg=-Wl,--wrap=atan2f" \
  "$cargo_bin" build --release -p nailong-server --bin cairn-server

bin="$root/target/release/cairn-server"
glibc_req=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sed 's/^GLIBC_//' | sort -V | tail -1)
if [ -z "$glibc_req" ]; then
  echo "could not determine glibc requirement" >&2
  exit 1
fi

install -Dm755 "$bin" "$stage/usr/bin/cairn-server"
install -Dm644 "packaging/linux/$app.desktop" "$stage/usr/share/applications/$app.desktop"
# 图标和启动器同一个，换个名字，两个包可以只装一个。
install -Dm644 packaging/linux/io.github.dkjsiogu.cairn.svg \
  "$stage/usr/share/icons/hicolor/scalable/apps/$app.svg"
for size in 16 24 32 48 64 128 256 512; do
  install -Dm644 "packaging/linux/icons/io.github.dkjsiogu.cairn-${size}.png" \
    "$stage/usr/share/icons/hicolor/${size}x${size}/apps/$app.png"
done
doc="$stage/usr/share/doc/$package"
install -Dm644 packaging/linux/copyright "$doc/copyright"
install -Dm644 LICENSE "$doc/LICENSE"
install -Dm644 THIRD_PARTY_NOTICES.md "$doc/THIRD_PARTY_NOTICES.md"
cat > "$doc/changelog.Debian" <<EOC
cairn-server ($version) unstable; urgency=medium

  * See https://github.com/dkjsiogu/cairn/blob/main/CHANGELOG.md

 -- dkjsiogu <123802475+dkjsiogu@users.noreply.github.com>  $(date -R)
EOC
gzip -9n "$doc/changelog.Debian"

chmod 755 "$stage"
mkdir -p "$stage/DEBIAN"
installed_kb=$(du -sk --exclude=DEBIAN "$stage" | cut -f1)
cat > "$stage/DEBIAN/control" <<EOC
Package: $package
Version: $version
Section: games
Priority: optional
Architecture: $arch
Installed-Size: $installed_kb
Maintainer: dkjsiogu <123802475+dkjsiogu@users.noreply.github.com>
Depends: libc6 (>= $glibc_req), libgcc-s1, libgl1, libegl1, libx11-6, libxext6, libxcursor1, libxi6, libxrandr2, libxkbcommon0
Recommends: fonts-noto-cjk
Homepage: https://github.com/dkjsiogu/cairn
Description: Minecraft server manager (Cairn server edition)
 Graphical manager for Minecraft: Java Edition servers. It adopts existing
 server folders in place or turns a client or modpack into a server, and
 handles console, players, mods, configuration, snapshots and rollback.
EOC
(cd "$stage" && find . -type f ! -path './DEBIAN/*' -printf '%P\n' | sort | xargs md5sum > DEBIAN/md5sums)

mkdir -p "$out_dir"
deb="$out_dir/${package}_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$stage" "$deb" >/dev/null
echo
echo "built: $deb"
dpkg-deb --info "$deb" | sed -n '1,22p'
