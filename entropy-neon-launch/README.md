# Entropy neon launch

Run `sh build.sh` from this folder. Requires Python 3 with venv and FFmpeg/ffprobe with libx264. First build installs only the pinned Python rendering dependencies. No browser, runtime app changes, remote rendering, narration or music samples.

Output: `entropy-neon-launch.mp4` (30 seconds, 1080p, 30 fps, original stereo electronic music) and `poster.jpg`. Intermediate audio/video and numeric verification logs live in `out/`; outputs and the virtual environment are excluded from Git.

`film.py` owns the deterministic animation, beat grid, synthesis and two-pass -14 LUFS master. `TREATMENT.md` records the creative decisions and shot plan; `CREDITS` records provenance. The radial wheel is a neon metaphor, not an app screen recording.

No visual review or playback was performed by the agent. The poster is generated directly from the animation; the human checks visuals and music before publication. Numeric verification decodes the final film and reports stream metadata and loudness. No subtitles: there is no speech, only in-world sign lettering.
