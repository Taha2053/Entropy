#!/usr/bin/env bash
# Install the Entropy .deb on a fresh Ubuntu container and use it like a user.
#
# Usage: scripts/test-deb-clean.sh path/to/entropy_X_amd64.deb [ubuntu-tag...]
#
# Inside each fresh container it:
#   1. installs the .deb with apt (proves no missing dependencies),
#   2. checks the installed desktop integration,
#   3. starts the tray daemon as a normal user under Xvfb and checks per-user
#      Dolphin/Nautilus integration is created,
#   4. opens the conversion wheel on a JPEG, clicks the first wedge and checks
#      a converted file appears while the source stays byte-identical,
#   5. removes the package.
# Xvfb, xdotool and dbus are installed only as test drivers, never by the .deb.
set -euo pipefail

deb=$(realpath "$1"); shift
tags=("${@:-24.04}")
repo=$(cd "$(dirname "$0")/.." && pwd)
# A real photo from the developer's QA folder when present; otherwise (CI)
# a deterministic 1200x800 JPEG drawn from scratch, so no file is needed.
fixture="$repo/Manual QA Tests/real-world/01-images/wikimedia-photo.jpg"
if [ ! -f "$fixture" ]; then
  generated=$(mktemp -d)
  trap 'rm -rf "$generated"' EXIT
  fixture="$generated/photo.jpg"
  python3 - "$fixture" <<'PY'
import sys
from PIL import Image, ImageDraw
image = Image.new("RGB", (1200, 800), (40, 90, 160))
draw = ImageDraw.Draw(image)
for i in range(0, 1200, 40):
    draw.line((i, 0, 1200 - i, 800), fill=(240, 190, 40), width=3)
draw.ellipse((420, 220, 780, 580), fill=(220, 60, 60))
image.save(sys.argv[1], quality=90)
PY
fi

for tag in "${tags[@]}"; do
  echo "=== ubuntu:$tag ==="
  docker run --rm -e DEBIAN_FRONTEND=noninteractive \
    -v "$deb:/pkg/entropy.deb:ro" -v "$fixture:/pkg/photo.jpg:ro" \
    "ubuntu:$tag" bash -euo pipefail -c '
      apt-get update -qq
      apt-get install -y -qq /pkg/entropy.deb >/tmp/apt.log 2>&1 || { cat /tmp/apt.log; exit 1; }
      echo "PASS installed: $(dpkg-query -W -f="\${Package} \${Version}" entropy)"
      newly=$(grep -c "^Setting up" /tmp/apt.log || true)
      echo "INFO packages set up by apt: $newly (entropy only means no extra dependencies)"
      for f in /usr/bin/entropy /usr/share/applications/io.entropy.Entropy.desktop \
               /usr/share/icons/hicolor/scalable/apps/io.entropy.Entropy.svg \
               /etc/xdg/autostart/io.entropy.Entropy.desktop /opt/entropy/AppRun; do
        test -e "$f" || { echo "FAIL missing $f"; exit 1; }
      done
      echo "PASS desktop integration files present"

      apt-get install -y -qq xvfb xdotool dbus-x11 >/dev/null 2>&1
      useradd -m tester
      install -o tester -m 644 /pkg/photo.jpg /home/tester/photo.jpg
      before=$(sha256sum /home/tester/photo.jpg | cut -d" " -f1)

      su tester -c "
        export HOME=/home/tester DISPLAY=:99
        Xvfb :99 -screen 0 1280x1024x24 -nolisten tcp >/dev/null 2>&1 &
        sleep 1
        eval \$(dbus-launch --sh-syntax)
        entropy --daemon >/tmp/daemon.log 2>&1 &
        sleep 6
        test -f ~/.local/share/kio/servicemenus/entropy.desktop && echo PASS dolphin service menu created
        test -x \"\$HOME/.local/share/nautilus/scripts/Entropy Radial Wheel\" && echo PASS nautilus script created
        grep -q /opt/entropy/AppRun ~/.local/share/kio/servicemenus/entropy.desktop && echo PASS menu points at installed app
        xdotool mousemove 640 500
        entropy --overlay --wheel conversion -- ~/photo.jpg >/tmp/overlay.log 2>&1 &
        sleep 6
        xdotool mousemove 672 422 click 1
        for i in \$(seq 1 60); do ls ~/photo_converted_* >/dev/null 2>&1 && break; sleep 1; done
        ls -l ~/photo_converted_* 2>/dev/null || { echo FAIL no converted output; tail -20 /tmp/daemon.log /tmp/overlay.log; exit 1; }
        echo PASS conversion produced \$(ls ~/photo_converted_*)
      "
      after=$(sha256sum /home/tester/photo.jpg | cut -d" " -f1)
      [ "$before" = "$after" ] && echo "PASS source unchanged" || { echo "FAIL source changed"; exit 1; }
      head -c 3 /home/tester/photo_converted_* | od -An -c | head -1
      apt-get remove -y -qq entropy >/dev/null 2>&1
      test ! -e /opt/entropy/AppRun && echo "PASS removed cleanly"
    '
done
