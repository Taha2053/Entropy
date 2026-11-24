#!/bin/sh
set -eu
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ ! -x "$HERE/.venv/bin/python" ]; then
    python3 -m venv "$HERE/.venv"
    "$HERE/.venv/bin/pip" install -r "$HERE/requirements.txt"
fi
"$HERE/.venv/bin/python" "$HERE/film.py"
ffprobe -v error -count_frames -show_entries stream=codec_name,width,height,r_frame_rate,nb_read_frames,duration -show_entries format=duration -of json "$HERE/entropy-neon-launch.mp4" > "$HERE/out/probe.json"
ffmpeg -hide_banner -i "$HERE/entropy-neon-launch.mp4" -af loudnorm=I=-14:TP=-1:print_format=json -f null - 2> "$HERE/out/verification.log"
printf '\nFilm: %s/entropy-neon-launch.mp4\n' "$HERE"
