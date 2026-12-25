#!/usr/bin/env bash
# System packages needed to compile src-tauri on Linux. Only jobs that compile the shell run this.
# Pass "bundle" to also install what installer bundling (AppImage/deb) needs.
set -euo pipefail
packages=(libwebkit2gtk-4.1-dev librsvg2-dev)
if [ "${1:-}" = "bundle" ]; then
  packages+=(libayatana-appindicator3-dev patchelf file)
fi
sudo apt-get update -qq
sudo apt-get install -y -qq --no-install-recommends "${packages[@]}"
