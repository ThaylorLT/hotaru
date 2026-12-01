#!/bin/sh
# Installs hotaru for this user: ~/.local/bin/hotaru, a menu entry and the icon.
# Run it from the unpacked folder:  sh install.sh      (sh install.sh --remove to undo)
set -e
cd "$(dirname "$0")"
bin="$HOME/.local/bin/hotaru"
desktop="$HOME/.local/share/applications/hotaru.desktop"
icon="$HOME/.local/share/icons/hicolor/256x256/apps/hotaru.png"

if [ "$1" = "--remove" ]; then
    rm -f "$bin" "$desktop" "$icon"
    echo "removed hotaru (your settings stay in ~/.config/hotaru)"
    exit 0
fi

install -Dm755 hotaru "$bin"
install -Dm644 hotaru.png "$icon"
mkdir -p "$(dirname "$desktop")"
sed "s|^Exec=.*|Exec=$bin|" hotaru.desktop > "$desktop"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$(dirname "$desktop")" || true
echo "installed: $bin (and a menu entry)"
cat <<'MSG'

hotaru uses your system's GStreamer and PipeWire. If it complains about a missing element, install:
  Arch:          gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav gst-plugin-pipewire libnice
  Debian/Ubuntu: gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav gstreamer1.0-pipewire gstreamer1.0-nice
  Fedora:        gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-plugin-openh264 gstreamer1-plugin-libav pipewire-gstreamer libnice-gstreamer1
On Hyprland, run `hotaru setup` once so /share also sends the sound of what you pick.
MSG
