#!/usr/bin/env bash
# Install the entropy-tauri .deb on a fresh Ubuntu container and check what a package can prove.
#
# Usage: scripts/test-tauri-deb-clean.sh path/to/entropy-tauri_X_amd64.deb [ubuntu-tag...]
#
# Inside each fresh container it checks that apt resolves every dependency from the distribution
# archive, the installed files exist, nothing is shared with the GTK package (`entropy`,
# /opt/entropy, /usr/bin/entropy), the binary resolves every shared library, `--version` runs and
# the package removes cleanly. It starts no window, no daemon and no engine, so it does NOT
# prove the wheel, tray, WebKit rendering or conversion work on a clean desktop: that remains the
# separate clean-Ubuntu human/runtime gate.
set -euo pipefail

deb=$(realpath "$1"); shift
tags=("${@:-24.04}")

for tag in "${tags[@]}"; do
  echo "=== ubuntu:$tag ==="
  docker run --rm -e DEBIAN_FRONTEND=noninteractive -v "$deb:/pkg/entropy-tauri.deb:ro" "ubuntu:$tag" \
    bash -euo pipefail -c '
      apt-get update -qq
      apt-get install -y -qq /pkg/entropy-tauri.deb >/tmp/apt.log 2>&1 || { cat /tmp/apt.log; exit 1; }
      echo "PASS installed: $(dpkg-query -W -f="\${Package} \${Version}" entropy-tauri)"
      for f in /usr/bin/entropy-tauri /opt/entropy-tauri/bin/entropy \
               /opt/entropy-tauri/share/entropy/engine-manifest.json \
               /usr/share/applications/entropy-tauri.desktop \
               /usr/share/icons/hicolor/128x128/apps/entropy-tauri.png \
               /usr/share/doc/entropy-tauri/copyright; do
        test -e "$f" || { echo "FAIL missing $f"; exit 1; }
      done
      for f in /usr/bin/entropy /opt/entropy /etc/xdg/autostart/io.entropy.Entropy.desktop \
               /usr/share/applications/io.entropy.Entropy.desktop; do
        if dpkg -L entropy-tauri | grep -qx "$f"; then echo "FAIL package owns the GTK path $f"; exit 1; fi
      done
      echo "PASS package files present; no GTK path owned"
      if ldd /opt/entropy-tauri/bin/entropy | grep "not found"; then echo "FAIL unresolved libraries"; exit 1; fi
      echo "PASS all shared libraries resolve"
      /usr/bin/entropy-tauri --version | grep -q "^entropy " && echo "PASS --version runs"
      apt-get remove -y -qq entropy-tauri >/dev/null 2>&1
      test ! -e /opt/entropy-tauri/bin/entropy && echo "PASS removed cleanly"
    '
done
