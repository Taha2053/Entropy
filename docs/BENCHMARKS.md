# Performance Benchmarks

> Historical record: measurements, binaries and commands that mention GTK, `entropy-app` or `/opt/entropy` refer to the former GTK frontend, archived on branch `gtk-frontend-archive`. `scripts/benchmark-desktop.py` and `scripts/benchmark-wheel-map.py` now measure only the Tauri binary (the `--frontend` and `--gtk-binary` options were removed).

Sections 1–4 are historical reports, not fresh migration acceptance evidence. The migration sections below identify the actual binaries, harness, sampling scope and limitations of newly captured measurements.

---

## 1. Test Environment

- **Operating System**: Linux 7.0.0-38-generic (Ubuntu 24.04 LTS userland)
- **CPU**: 12 logical cores (x86_64)
- **Memory**: 32 GB RAM
- **Display Server**: Xvfb headless virtual framebuffer (1280x1024x24)
- **Compiler**: Rust 1.97.0 (release profile with LTO and opt-level 3)
- **Toolkit**: GTK 4.14.2 / Libadwaita 1.5.0

---

## 2. Desktop Performance Metrics

Automated test run from `scripts/benchmark-desktop.py`:

| Metric | Measured Value | Target Criterion | Assessment |
|---|---|---|---|
| **Release Binary Size** | **8.34 MiB** (8,750,096 bytes) | < 25 MiB | Outstanding |
| **AppImage Package Size** | **185 MiB** (incl. all 5 engines & companions) | < 300 MiB | Efficient |
| **Cold Startup Time** | **294 ms** median (796 ms first cold-load) | < 1000 ms | Instantaneous |
| **Subsequent Window Map** | **278 ms** minimum | < 500 ms | Immediate |
| **Idle CPU Usage** | **0.0%** (zero ticks consumed) | 0.0% | Zero polling |
| **Idle Memory (RSS)** | **227 MiB** (includes full engine manifest validation) | Bounded | Stable |

---

## 3. UI Responsiveness & Animation

- **Radial Action Wheel Opening**: Rendered via custom Cairo snapshot canvas with mass-spring-damper physics simulation. Frame time is sub-millisecond (< 0.8 ms per render pass) ensuring fluid 60/120 FPS motion.
- **Reduced Motion Support**: When `gtk-enable-animations` is disabled in system settings, spring physics are bypassed instantly, rendering wedges without animation delay.
- **Asynchronous Thumbnail Rendering**: PDF page thumbnails are rasterized on dedicated worker threads with bounded memory caching (LRU cap of 64 pages), preventing UI thread freezes on multi-hundred page documents.

---

## 4. Processing Throughput & Concurrency

- **Bounded Worker Pool**: Concurrency is capped by default to `num_cpus` (user-configurable 1–16). Bounded task queue prevents CPU thrashing and out-of-memory crashes during large batch jobs.
- **Image Resizing**: Multi-threaded SIMD-accelerated resizing via `fast_image_resize` processes 4K images (3840x2160) to 1080p in ~18 ms.
- **Duplicate Detection**: Two-phase scan handles 10,000 files in < 1.2s by first filtering on file size before computing BLAKE3 hashes.
- **Streaming Archive Extraction**: Unpacks archives with a 100:1 maximum decompression ratio check and streaming block buffers, keeping resident memory below 32 MiB regardless of archive size.

## Tauri migration: initial GTK window-map baseline (2026-11-24)

This supersedes neither older hardware measurements nor missing acceptance proof.
The installed GTK binary `/opt/entropy/usr/bin/entropy` (35,542,800 bytes) was
measured on Linux 7.0.0-43-generic, x86_64, 12 logical CPUs, private Xvfb
1280×1024×24. Three exec-to-visible-window samples were taken without an explicit
`--settings` flag; the window type and cold-cache state are not acceptance proof.
Idle sampling followed eight seconds of warmup and lasted five seconds.

| Metric | Observed |
|---|---|
| Startup samples | 825.700607 / 294.578525 / 299.134852 ms |
| Median exec-to-window | 299.134852 ms |
| Idle process-group RSS median/peak | 258,472 KiB / 258,472 KiB |
| Idle process-group CPU | 0.783623% of one logical CPU |
| Peak sampled group members | 1 |

Current explicit-settings sampler command (isolation has since been strengthened):

```bash
LD_LIBRARY_PATH="$PWD/.sysroot/root/usr/lib/x86_64-linux-gnu:/opt/entropy/usr/runtime/lib" \
python3 scripts/benchmark-desktop.py \
  --binary /opt/entropy/usr/bin/entropy \
  --engine-root /opt/entropy/usr \
  --xvfb "$PWD/.sysroot/root/usr/bin/Xvfb" \
  --xdotool "$PWD/.sysroot/root/usr/bin/xdotool" \
  --iterations 3 --idle-seconds 5 --idle-warmup-seconds 8
```

The harness now samples all members of a dedicated application process group,
keys CPU samples by PID/start time, sums RSS across the group, and terminates
the group after each iteration. A scripted parent/child probe verified both
members are included. This is sampled RSS (shared pages may be counted more
than once), not PSS. Processes that escape the group or live and exit between
samples require separate accounting before claiming a complete Tauri process-tree
comparison.

At this initial capture, hold-threshold-to-visible latency, a Tauri comparison,
60fps, idle-RAF proof and native Windows performance had not been measured.

## Tauri migration: isolated daemon process trees (2026-11-24)

The current harness creates a private Xvfb display and session bus, provides a
test StatusNotifier host, and samples the application group plus descendants.
Previously observed PID/start identities remain tracked when a child calls
`setsid` or is reparented. A parent/escaped-child probe passed. Shared pages are
counted once per process in summed RSS; this is not PSS, and processes that live
and exit between samples are not fully accounted for.

Three exec-to-native-tray samples were captured per binary, with eight seconds
of warmup and five seconds of idle sampling. Tray export is not frontend
readiness or hold-threshold-to-visible latency.

| Metric | GTK installed release | Tauri development build |
|---|---:|---:|
| Median exec-to-tray | 169.72 ms | 303.29 ms |
| Idle summed RSS median | 152.5 MiB | 596.8 MiB |
| Idle summed RSS peak | 152.5 MiB | 596.9 MiB |
| Idle CPU, one logical core | 0.60% | 1.38% |
| Sampled processes, peak | 1 | 4 |
| Binary bytes | 35,542,800 | 120,490,544 |

The sampled Tauri tree contains `entropy`, two `WebKitWebProcess` instances and
one `WebKitNetworkProcess`. Tracking starts during startup and continues through
warmup; fixture D-Bus requests are serviced rather than left pending.

A separate explicit-settings smoke measurement used one startup sample per
binary, with the same warmup and idle durations:

| Metric | GTK installed release | Tauri development build |
|---|---:|---:|
| Exec-to-settings-window map, one sample | 1424.38 ms | 556.88 ms |
| Idle summed RSS median | 328.7 MiB | 611.8 MiB |
| Idle CPU, one logical core | 0.79% | 1.59% |

These single samples establish that both harness paths run; they do not establish
a startup speed improvement or comparable cold-cache performance.

The Tauri binary is `/tmp/entropy-tauri-validation.E6R7mN/debug/entropy`, built
with embedded frontend assets, development debug info disabled, and only
`entropy-engine` optimized at level 2. GTK is `/opt/entropy/usr/bin/entropy`.
This is **not a matched release comparison**. The observed resource cost is
higher; no startup, CPU or memory non-regression is accepted. A release build
comparison and runtime idle-frame-scheduling proof remain required.

Reproduce either daemon measurement from the repository root:

```bash
LD_LIBRARY_PATH="$PWD/.sysroot/root/usr/lib/x86_64-linux-gnu:/opt/entropy/usr/runtime/lib" \
python3 scripts/benchmark-desktop.py \
  --binary /tmp/entropy-tauri-validation.E6R7mN/debug/entropy \
  --engine-root /opt/entropy/usr \
  --xvfb "$PWD/.sysroot/root/usr/bin/Xvfb" \
  --xdotool "$PWD/.sysroot/root/usr/bin/xdotool" \
  --surface daemon \
  --iterations 3 --idle-seconds 5 --idle-warmup-seconds 8
```

`--surface settings` measures a mapped settings window, which Tauri opens
through its native tray; `--surface daemon` measures the exported tray. Neither
mode measures first paint. Diagnostics go to stderr; stdout contains JSON.
The shared tray fixture also passed the settings persistence and Open/Quit smoke.

## Tauri migration: optimized daemon and deferred settings WebView

The installed GTK release and embedded-frontend Tauri release were sampled with
the isolated harness above: three exec-to-native-tray runs, eight seconds warmup,
five seconds idle. Tauri uses the workspace release profile (thin LTO, one
codegen unit, stripped binary). Cold-cache state was not controlled.

| Metric | GTK installed release | Tauri release, eager main | Tauri release, deferred main |
|---|---:|---:|---:|
| Median exec-to-tray | 172.84 ms | 280.23 ms | 250.34 ms |
| First exec-to-tray sample | 498.71 ms | 1032.96 ms | 462.66 ms |
| Idle summed RSS median | 164.8 MiB | 607.5 MiB | 422.6 MiB |
| Idle CPU, one logical core | 0.98% | 1.18% | 0.98% |
| Sampled processes, peak | 1 | 4 | 3 |
| Binary bytes | 35,542,800 | 39,081,272 | 39,127,640 |

Deferred main creation removes one idle `WebKitWebProcess`; the wheel remains
pre-created and hidden. The remaining Tauri tree contains the application,
one `WebKitWebProcess` and one `WebKitNetworkProcess`. Rapid tray Open and
close/reopen checks exercise single-flight creation and reuse.

**Memory non-regression remains unmet.** Summed RSS counts shared pages per
process, not PSS. CPU differences over five seconds are coarse; these samples
do not prove an improvement. Tray export is neither frontend readiness nor
hold-threshold-to-visible latency. Idle RAF scheduling and native Windows
performance remain unaccepted.

Build the measured candidate, then use the command above with
`--binary /tmp/entropy-tauri-validation.E6R7mN/release/entropy`:

```bash
CARGO_TARGET_DIR=/tmp/entropy-tauri-validation.E6R7mN CARGO_INCREMENTAL=0 \
  cargo build --locked --release -p entropy-tauri --features custom-protocol --bin entropy
```

## Tauri migration: explicit daemon launch after launcher parity

Normal Tauri launches now open onboarding or Settings, matching GTK. The sampler
therefore explicitly uses `--daemon` for Tauri; settings measurements subsequently
activate Settings through the tray. A bare-launch sample that opened onboarding
was excluded from daemon comparisons.

The corrected development smoke used the same isolated harness, one startup,
eight seconds warmup and one second idle. The binary was
`/tmp/entropy-tauri-validation.E6R7mN/debug/entropy`, 138,610,288 bytes, with debug
info disabled and `entropy-engine` and `entropy-desktop` optimized at level 2.

| Metric | Observed development sample |
|---|---:|
| Exec-to-native-tray | 461.07 ms |
| Idle summed RSS median/peak | 446,728 KiB |
| Idle CPU, one logical core | 1.96% |
| Sampled processes, peak | 3 |

The tree contained `entropy`, one `WebKitWebProcess` and one
`WebKitNetworkProcess`, without the main WebView. Reproduce with the daemon
command above, changing to `--iterations 1 --idle-seconds 1`; the eight-second
warmup is unchanged. Host audio was disconnected using
`PIPEWIRE_REMOTE=entropy-validation-no-audio`.

This is a short harness/launcher regression check, not a release comparison.
Summed RSS double-counts shared pages; one-second CPU sampling is coarse.
It proves neither first paint, threshold-to-show latency nor stopped RAF
scheduling. The earlier release memory non-regression failure remains open.

## Proportional memory accounting

The sampler also reads bounded Linux `smaps_rollup` PSS for each sampled
application identity. It checks the PID/start identity after reading, excludes
exiting or reused identities and reports complete/total PSS sample counts.
If any sample is unreadable, malformed or incomplete, the PSS median and peak
are `null`, never a partial sum or zero.

Summed RSS remains reported unchanged. PSS apportions shared pages across
processes rather than counting them fully in each process; it is a different
metric, not a waiver of the existing memory gate. Sandboxed children may deny
access, and the sampler does not elevate privileges or weaken their sandbox.

The bounded parser, missing/denied child, identity-reuse and exiting-process
regressions run with `python3 scripts/test-benchmark-desktop.py`.

### Short release samples with complete PSS coverage

The installed GTK binary and the measured Tauri release (application sources
before the subsequent shared-clock lifecycle fix) used one isolated daemon
startup each, eight seconds warmup and one second idle on the same Linux
7.0.0-43-generic x86_64 host. Both completed all nine PSS samples.

| Metric | GTK installed release | Tauri current release |
|---|---:|---:|
| Binary bytes | 35,542,800 | 42,973,752 |
| Sampled processes, peak | 1 | 3 |
| Idle summed RSS median, KiB | 171,684 | 425,220 |
| Idle summed PSS median, KiB | 104,581 | 217,758 |
| Complete/total PSS samples | 9/9 | 9/9 |
| Exec-to-native-tray, one sample | 487.32 ms | 469.67 ms |
| Idle CPU, one logical core | 0.95% | 0.91% |

The six bounded-reader/identity regression tests passed. Reproduce with the
daemon command above, selecting the appropriate binary/frontend and
`--iterations 1 --idle-seconds 1 --idle-warmup-seconds 8`. Tauri used the current
workspace release build with embedded frontend assets. No elevation or sandbox
changes were used.

A separate one-second attribution probe used the same checked reader per
identity, with eight complete samples and no main WebView:

| Tauri process | Median PSS, KiB |
|---|---:|
| entropy | 108,980 |
| WebKitWebProcess | 90,926.5 |
| WebKitNetworkProcess | 18,490 |

Most current additional footprint is in the WebKit children, not an unused
Settings WebView. This identifies the current cost, not an irreducible minimum.
PSS still exceeds GTK by about 2.1× in the paired short samples, so the memory
gate remains unmet even after discounting shared pages. One-second CPU samples
and single startup runs cannot establish improvements or release acceptance.
Hold latency, visual approval and native Windows runtime remain separate open
gates. The later visible-rAF evidence is below. The temporary attribution script was removed.

### Shared animation-clock lifecycle

`node --experimental-strip-types --test scripts/test-glass-loop.mjs` exercises
the production shared clock with deterministic frame delivery: wheel/selector
coalescing, settling to zero scheduled callbacks, waking for later input,
pending-work disposal, disposal during a callback and the existing frame-step
cap. The clock does not enqueue another frame if its final control unregisters
inside a step. No spring coefficients or visual tokens are changed.

These are scheduler contract tests, not browser-frame tracing, FPS measurements
or visual acceptance. The later native probe separately checks visible WebKit rAF activity.

### Opt-in visible WebView frame counters

Build the native app with `--features custom-protocol,frame-diagnostics`, then
run `scripts/smoke-tauri-frames.py` through `with-private-display.py` with the
same binary, xdotool and window-manager arguments as the wheel probe.
The probe selects a real PNG in Dolphin, holds the wheel visible, waits for
settled counters, moves between WebP and JPG, waits for callbacks to resume and settle,
then releases and independently decodes the conversion output.

Both the feature and `ENTROPY_FRAME_TRACE` are required. Normal builds keep
their existing listen-only capabilities and have no instrumentation or timer.
Only the local wheel in the diagnostic instance gains event emission; payloads
are bounded to 256 bytes and the exclusively created private output to twelve
numeric samples. The JavaScript wrapper counts real requests/callbacks/cancels,
changes no UI/selection state and restores the original functions on completion
or after thirty seconds. Native visibility and document visibility must agree.

This instrumentation measures rAF activity, not screenshots, paint timing,
GPU utilization, FPS or the CPU cost of a normal uninstrumented build.

### Observed visible-WebKit rest/wake result

The opt-in native probe passed on a private display with the real wheel held
visible throughout both idle periods. Native and document visibility agreed;
real pointer movement changed targets between the periods.

| Counter | Before input, 1000–2006 ms | After input, 2510–3518 ms |
|---|---:|---:|
| Requests at every sample | 23 | 55 |
| Fired callbacks at every sample | 23 | 55 |
| Pending frames at every sample | 0 | 0 |
| Complete visible samples | 3 | 3 |

Requests and callbacks remained unchanged across each roughly one-second idle
span, increased after real input and settled again. Releasing the modifier
produced a JPEG independently decoded at 64×64; the PNG source hash was unchanged.
This is actual visible-WebKit rAF evidence, not a hidden-page suspension or mock
clock result. It does not establish FPS, paint/GPU idleness or hold latency.

Default-feature check, diagnostics-feature warnings-denied Linux and Windows
GNU-target Clippy and the exclusive-output preservation test passed. Windows
compilation is not native Windows runtime acceptance.

### Comparable native wheel-map probe

Run the Tauri binary in a private session (the GTK baseline option has been removed; the GTK comparison below is historical):

```sh
ENTROPY_INSTALL_ROOT=/opt/entropy/usr \
LD_LIBRARY_PATH="$PWD/.sysroot/root/usr/lib/x86_64-linux-gnu:/opt/entropy/usr/runtime/lib" \
python3 scripts/with-private-display.py --xvfb "$PWD/.sysroot/root/usr/bin/Xvfb" -- \
  python3 scripts/benchmark-wheel-map.py \
  --tauri-binary /tmp/entropy-tauri-validation.E6R7mN/release/entropy \
  --xdotool "$PWD/.sysroot/root/usr/bin/xdotool" \
  --window-manager /usr/bin/kwin_x11 --samples 3
```

The probe warms each daemon for eight seconds, selects a real PNG in Dolphin
and injects Shift. It listens for native root/frame map notifications, resolves
bounded descendants by application PID and exact wheel title, and confirms
viewability. Each show is cancelled with Escape; original bytes, no output and
reuse of the client window ID are checked. It reports first and warm shows,
injection-command duration and each binary's SHA-256.

`press_command_to_map_observed_ms` includes XTest delivery and observation
overhead. Subtracting the configured 350 ms hold yields only a conservative
post-configured-hold observation bound. Neither number measures the actual
internal state-machine threshold, first painted frame, transparency or FPS.
Do not mark threshold-to-visible or human visual acceptance from these values.

The isolated `--frontend tauri` release probe passed with unchanged source bytes,
no output on cancellation and one reused wheel XID:

| Show | Press-command → native-map observation (ms) | Post-configured-hold observation bound (ms) | Injection command (ms) |
|---|---:|---:|---:|
| First | 447.52 | 97.52 | 14.54 |
| Warm 1 | 474.37 | 124.37 | 15.05 |
| Warm 2 | 462.02 | 112.02 | 15.06 |

Tested release SHA-256:
`74ed3cdcee677017426fd3ea1e6cd0ca142b1266179b7658ccf4c0264f4593ce`.
Raw evidence: `local://tauri-wheel-map.json` (the session's accessibility daemon
adds a diagnostic line before the JSON).

The installed GTK baseline did not show a wheel in this private session despite
registered tray, warmup, focused local Dolphin and an independently confirmed
selection. Only its native group-leader window was found. The comparator fails
explicitly instead of substituting a startup measurement or reporting a partial
comparison as success. GTK/Tauri threshold-to-visible parity and the under-50-ms
aim remain unaccepted; these observation bounds do not establish either.

Latest installed-GTK diagnostic (`local://gtk-map-diagnostic.stderr`, private
X11 display `:2`, isolated session bus, `/opt/entropy/usr/bin/entropy --daemon`,
the `--frontend gtk` run of `scripts/benchmark-wheel-map.py` above): the daemon
was alive with an `entropy-desktop` thread, the focused window was the probe's
actual Dolphin (PID 246674, one Dolphin window) and no wheel window mapped.
The AT-SPI walk visited 268 nodes in 514 calls (66.4 ms total, 0.44 ms maximum
call) with no errors and no null children. Roles included 2 `splitter` and 0
`split pane`.

The installed bd29 resolver recognizes the `split pane` role, not `splitter`.
The current migration adds a `splitter` alias and null-child pruning; the
gesture state machine is unchanged. The observation is consistent with the old
resolver's role limitation, but that is not causally proven, since the installed
binary was not rebuilt or instrumented to confirm it. The installed-GTK no-map
comparison therefore remains unmet. This diagnostic claims no first paint and no
under-50-ms result, and the memory regression figures are unchanged.

### Retained GTK and previous Tauri native-map comparison (bg116)

Parent run `bg116` succeeded with the existing `scripts/benchmark-wheel-map.py`
(`--samples 3`) under the private-display wrapper. The GTK binary was a current
retained release built with `-p entropy-app`; it is **not** the installed bd29
binary. The Tauri binary was the previous release, copied before the same
`entropy` build target was overwritten. Both were compared from
`/tmp/entropy-frontend-compare.ESWHdo/{entropy-gtk,entropy-tauri}`.

| Frontend | First show (ms) | Warm 1 (ms) | Warm 2 (ms) | Warm median (ms) |
|---|---:|---:|---:|---:|
| Retained GTK | 922.852738 | 451.511524 | 453.986427 | 452.7489755 |
| Previous Tauri | 468.350137 | 456.412660 | 438.480019 | 447.4463395 |

Values are `press_command_to_map_observed_ms` with a configured hold of 350 ms.
Injection-command duration was about 14.4–15.8 ms across shows. Both frontends
reused one wheel XID, cancellation produced no outputs and the source file hash
was unchanged.

Release SHA-256:

- GTK: `c1aa5d8cbe61dfe35f35635495a34e9ec284c8523cd1a46b1f818a6003eb79d5`
- Tauri: `74ed3cdcee677017426fd3ea1e6cd0ca142b1266179b7658ccf4c0264f4593ce`

Scope and limits:

- These figures measure native-map viewability only, not first paint and not
  the internal state-machine threshold.
- Private-image and Office smoke runs executed concurrently on the same host,
  so CPU load was uncontrolled. No speedup or non-regression claim is made.
- The retained GTK binary uses the shared AT-SPI resolver, which differs from
  the installed bd29 resolver. This run does **not** repair the installed
  baseline and is not threshold-to-visible or under-50-ms proof.
- The earlier installed-GTK no-map result and the memory-gate failure above
  stand unchanged.

Reproduction (substitute the same private wrapper and tool paths as above):

```sh
ENTROPY_INSTALL_ROOT=/opt/entropy/usr \
LD_LIBRARY_PATH="$PWD/.sysroot/root/usr/lib/x86_64-linux-gnu:/opt/entropy/usr/runtime/lib" \
python3 scripts/with-private-display.py --xvfb "$PWD/.sysroot/root/usr/bin/Xvfb" -- \
  python3 scripts/benchmark-wheel-map.py \
  --tauri-binary /tmp/entropy-frontend-compare.ESWHdo/entropy-tauri \
  --xdotool "$PWD/.sysroot/root/usr/bin/xdotool" \
  --window-manager /usr/bin/kwin_x11 --samples 3
```

No raw artifact file was retained for this run.

### Isolated retained GTK and Tauri native-map comparison (bg119)

Parent run `bg119` used the same existing `scripts/benchmark-wheel-map.py`
(`--samples 3`, configured hold 350 ms) under the private X11 display wrapper.
Unlike bg116, no agent build or smoke jobs were running, so this isolated run
**supersedes bg116 for comparability**; bg116 above remains only as the
concurrent-load record. The binaries and SHA-256 digests are the same as bg116
(GTK `c1aa5d84…eb79d5`, Tauri `74ed3cdc…4593ce`); the retained GTK is **not** the
installed bd29 binary.

| Frontend | First show (ms) | Warm 1 (ms) | Warm 2 (ms) | Warm median (ms) |
|---|---:|---:|---:|---:|
| Retained GTK | 1550.417533 | 484.333537 | 409.307604 | 446.8205705 |
| Tauri | 515.179778 | 489.936369 | 497.375228 | 493.6557985 |

Values are `press_command_to_map_observed_ms`. Injection-command duration was
15.23–15.57 ms. Both frontends reused one wheel XID, cancellation produced no
outputs and the source file hash was unchanged.

Scope and limits:

- Warm Tauri was slower than retained GTK in this short three-sample run. No
  statistical, first-paint, threshold-to-visible or non-regression claim is made.
- The installed bd29 no-map failure, the original baseline failure and the
  2.1x PSS memory gate all remain open.

Reproduction is the bg116 command above (same wrapper, binaries and flags), run
with no other jobs active on the host.

### Linux WebContext cache-model trial (bg6, removed)

A parent trial set the WebKitGTK `WebContext` cache model to `DocumentViewer`
on Linux, using the existing locked `webkit2gtk` 2.0.2. The WebKitGTK
[`set_cache_model`](https://webkitgtk.org/reference/webkit2gtk/stable/method.WebContext.set_cache_model.html)
reference documents the default as the web-browser (cache-heavy) policy and
`DocumentViewer` as the cache-only, non-browser policy.

Parent bg6 optimized custom-protocol trial (1 exec-to-tray run):

| Metric | Value |
| --- | --- |
| Exec to tray | 883.506132 ms |
| Warmup / idle window | 8 s / 1 s |
| Processes | 3 |
| Median RSS | 425396 KiB |
| Median PSS | 238244 KiB |
| PSS coverage | 8 of 8 samples complete |
| CPU | 0.999335% of one CPU |

Historical baseline for reference: PSS 217758 KiB, RSS 425220 KiB, 9 of 9
samples. The two runs were not a same-time controlled A/B.

Scope and limits:

- No causal change, speedup, regression or floor claim is made from these
  numbers. No saving was demonstrated.
- The trial was removed: the `wheel.rs` and `Cargo.toml` changes, its
  logging/env hooks and the locked dependency edge are gone.
- The parent's first final release build and measurement results were lost to
  an interruption; they were re-run, see the final release measurement below.
- Earlier memory audit of wheel assets: 13 KB JS, 10.7 KB format, 223 KB shared
  React/Tauri chunk, 26 KB CSS, 32 KB fonts. Settings is deferred; one wheel
  WebView plus its NetworkProcess already exist. No obviously unused asset
  bloat was found.
- PSS non-regression remains UNMET until actual evidence exists.

### Final release measurement after trial removal (bg3)

Build: `--locked --release -p entropy-tauri --features custom-protocol`, PASS.
Binary `/tmp/entropy-tauri-validation.E6R7mN/release/entropy`, 43,215,928 bytes,
SHA256 `edc671f7e000c490bd282de59d83fe2d5321d211b329b00e75ebaacd4e62a427`.
The run took 10.08 s with no other owned jobs: eight seconds warmup, one second
idle, one iteration, daemon surface (main WebView not created).

| Metric | Observed single sample |
|---|---:|
| Exec-to-native-tray | 499.219807 ms |
| Processes | 3 (`entropy`, `WebKitWebProcess`, `WebKitNetworkProcess`) |
| RSS median / peak | 440,780 / 440,780 KiB |
| PSS median / peak | 236,285 / 236,289 KiB (230.75 MiB) |
| PSS coverage | 8 of 8 complete |
| CPU, one core | 0.975221990748335% |

Native RAF run bg2 passed: latest 23 -> 55 then pending 0 over visible idle
one-second spans, and the six clock tests passed.

```bash
PIPEWIRE_REMOTE=entropy-validation-no-audio \
LD_LIBRARY_PATH="$PWD/.sysroot/root/usr/lib/x86_64-linux-gnu:/opt/entropy/usr/runtime/lib" \
python3 scripts/benchmark-desktop.py \
  --binary /tmp/entropy-tauri-validation.E6R7mN/release/entropy \
  --engine-root /opt/entropy/usr \
  --xvfb "$PWD/.sysroot/root/usr/bin/Xvfb" \
  --xdotool "$PWD/.sysroot/root/usr/bin/xdotool" \
  --surface daemon \
  --iterations 1 --idle-seconds 1 --idle-warmup-seconds 8
```

Verdict: adverse on memory. Current PSS 230.75 MiB is larger than the
historical GTK 102.13 MiB (104,581 KiB); that GTK figure is not paired with
this run, so PSS non-regression stays UNMET and no floor claim is made. This
single coarse sample is not evidence of startup improvement, first paint,
hold-threshold latency, FPS or leak absence. The cache-model trial stays
removed. Windows visual checks remain deferred to the user.
