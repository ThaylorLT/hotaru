#!/bin/sh
# Builds hotaru for Linux and packs it: native/dist/hotaru-linux-x86_64-<version>.tar.gz
# (the binary, a .desktop entry, the icon and install.sh). Uses the system's GStreamer at run time.
#   cd native && packaging/linux/package.sh
set -e
cd "$(dirname "$0")/../.."
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release --features packaged   # packaged: checks for updates
dir="dist/hotaru-linux-x86_64-$version"
rm -rf "$dir" && mkdir -p "$dir"
cp target/release/hotaru packaging/linux/hotaru.desktop packaging/linux/install.sh "$dir/"
cp ui/icons/hotaru.png "$dir/hotaru.png"
strip "$dir/hotaru" 2>/dev/null || true
tar -C dist -czf "$dir.tar.gz" "$(basename "$dir")"
rm -rf "$dir"
echo "done: $dir.tar.gz"
