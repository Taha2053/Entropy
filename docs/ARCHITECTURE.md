# Entropy architecture

## Decision

Entropy uses Rust 2024 with GTK 4.14 and libadwaita 1.5 for Ubuntu 24.04. GTK wins over Qt 6.4 on this target because Ubuntu ships GTK in `main`, gtk4-rs exposes the custom snapshot and event-controller APIs needed by the radial wheel without a C++/QML boundary, and the runtime is already part of the default GNOME desktop. Qt remains a valid future frontend option, but it is not part of the core.

GTK and libadwaita are normal desktop runtime requirements. Every file-processing engine is private application data and is resolved by absolute path from the installation root. Entropy never searches `PATH` for an engine.

KDE Plasma / X11 supports the signature drag gesture through an active XDND v5 destination, not passive payload observation. XFixes reports `XdndSelection` owner changes; button-1 state and pointer motion establish a drag; an override-redirect `XdndAware` window maps under the cursor before Dolphin resolves its target. The destination accepts only `text/uri-list`, negotiates Copy exclusively, validates every local filesystem object, and unmaps on every terminal state. Shift, Ctrl, and Alt state selects the wheel category without reading key content.

On XRes 1.2 servers, the XDND adapter identifies the source's local process and
ignores drags owned by Entropy before mapping the destination. Internal page
reordering must not be intercepted by the global wheel. This is source
eligibility, not a change to the hold/release state machines or Copy-only drop
negotiation; Windows already limits drag-origin probing to Explorer surfaces.

## Workspace

- `entropy-core`: platform-independent file detection, capability registry, operation values, configuration, and organizer document model.
- `entropy-engine`: platform-independent scheduling plus in-process image/archive/PDF/document/spreadsheet/subtitle implementations; absolute-path adapters for the bundled FFmpeg, FFprobe, QPDF (optional), Ghostscript, jpegtran, heif-dec/heif-enc, bsdtar, and LibreOffice. `BackendRegistry::REQUIRED_ENGINES` lists every engine except QPDF and PDFium. PDFium is represented in the package manifest but has no runtime adapter call.
- `entropy-app`: GTK/libadwaita UI and Linux desktop adapters. No processing algorithms live here.

Only these three crates are allowed initially. A new crate requires a demonstrated build or ownership boundary.

### Tauri migration branch

GTK remains the supported frontend until all migration acceptance checks pass.
The in-progress migration adds two concrete ownership boundaries:

- `entropy-desktop`: shared processing bridge, selection detection, private bundle
  location and native X11/Windows trigger adapters. It may use desktop APIs behind
  platform guards, but imports no GTK/libadwaita UI.
- `entropy-tauri`: Tauri v2 windows, tray, scoped commands and React/Tailwind
  presentation. Its frontend reuses the local website's glass components and
  bundled assets; see root `DESIGN.md` and `design-tokens.json`.

`entropy-core` and `entropy-engine` remain independent of both frontend toolkits
and desktop APIs. Native gesture state machines are shared rather than rewritten
in JavaScript. Migration source presence does not establish feature parity.

The GTK and Tauri file-action adapters call the same bounded
`entropy-desktop::file_ops` routines and native terminal launcher. Extraction
does not change Copy/Duplicate/Move algorithms, collision handling, budgets or
cross-device Move behavior.

Launcher resolution, autostart overrides, desktop service-menu generation and
Windows registry integration now live in `entropy-desktop::platform`; GTK and
Tauri reuse that implementation. Settings read the native startup state at
startup. Only a changed login preference edits its OS entry, so unrelated saves
do not replace an existing installed launcher.

Explicit launches share `entropy-desktop::launch` with GTK. The Tauri daemon
forwards native argv and the caller's working directory through a bounded local
socket/named pipe, without UTF-8 conversion. Frames cap at 4 MiB with a three-second
I/O budget. Linux authenticates both peers by effective UID; Windows namespaces
by SID/session, restricts the pipe DACL and verifies the server owner. Explorer
batching reuses the original coalescer and quiet period.

Explicit wheel sessions use an opaque token and native selection/hit testing.
Only these sessions take focus; modifier/drag sessions remain passive. The
committed renderer acknowledges readiness before an explicit window is shown.
Paths never round-trip through the renderer to choose an action.

Default launches preserve GTK's activation policy: Welcome until onboarding is
completed, Settings afterwards. Explicit daemon launches stay windowless.
The X11 wheel's GTK widget is realized at startup, allocating its native surface
without mapping/focusing it; the first trigger reuses that surface rather than
paying first-show realization cost.

GTK and Tauri share the job-notification message policy. Tauri delivers finished
job notifications through its native SDK from the backend event bridge, honoring
the saved enable flag. Notification preparation failures use the existing status
channel; actual delivery is asynchronous. No notification IPC permission is
granted to frontend windows.
Essential action-error notifications remain enabled independently of optional
job-result notifications, matching GTK's windowless-daemon behavior.

The Tauri processing event bridge blocks on its existing bounded channel after
engine initialization; it does not poll at idle. GTK retains its nonblocking
main-loop receiver. Both consumers use the same processing worker and shutdown
cancellation semantics.

Tauri history output access uses bounded native job-ID/output-index references.
Rendered paths and errors are display-only UTF-8 strings; native paths never
round-trip through the renderer. Opening an output revalidates its cached path
before using the platform file association. The deferred main window requests
current-session results even when persistent history is disabled, and finished
rows obey the existing history limit without discarding active jobs.

Wheel sound is native presentation feedback, not an engine operation. Linux
keeps bounded overlapping playback processes and one private cached asset;
shutdown kills and reaps only owned players. Windows plays the embedded wave
asynchronously through its system API. Idle playback leaves no polling thread.

Local application shortcuts observe only the main window's own key events.
Native code parses the saved GTK-style accelerator schema and owns remembered
file/action snapshots; the renderer sends a closed intent, never paths or an
arbitrary operation. Picker and repeat validation run off the async/UI loops.
Snapshots share path ownership and repeat revalidates current files and catalog
availability. Obsolete renderer path/action commands have been removed.

Native sharing resides in `entropy-desktop::share`, with the existing bounded
OBEX client in `entropy-desktop::obex`. Frontends provide UI-thread dispatch and
the Windows owner handle through `ShareHost`. Linux retains the absolute-path
desktop recipient picker and validated private ZIP staging; Windows retains the
system share sheet and Bluetooth device picker/RFCOMM transport. No processing
engine lookup or conversion algorithm changes.

The native shelf keeps a 500-item opaque-ID model and revalidates its paths before
Copy-only OS drags. GTK consumes the physical release during a native drag, so
drag-end clears the originating WebView's local press outside its content before
accepting another click. This dispatch never changes global pointer/button state
or the desktop gesture state machines. Shelf close clears its model and hides
the reusable utility window.

Tauri editors keep input paths in native sessions. Their commands require the
dedicated window label and session ID; renderers receive display metadata,
opaque page IDs and bounded preview bytes. Image edits reuse typed engine
options. The PDF organizer reuses `OrganizerDocument`, structural exports and
the isolated parser. The Tauri binary handles PDF-worker mode before starting
any GUI, just like the retained GTK entrypoint.

Image previews are EXIF-oriented RGBA with a maximum edge of 1400 pixels. PDF
previews retain the GTK 160×208/32 MiB per-PNG bounds; native and browser encoded
caches each cap at 128 MiB. The browser rejects a preview when its active set
fills the budget rather than repeatedly evicting and requesting visible pages.
Only image CSP sources gain `blob:` for these previews; no renderer filesystem
or shell permission is introduced.


## Stable domain interfaces

```rust
pub enum FileKind { Image, Video, Audio, Pdf, Document, Slide, Spreadsheet, Subtitle, Archive, Directory, Unknown }

pub struct DetectedFile {
    pub path: PathBuf,
    pub kind: FileKind,
    pub mime: String,
    pub size: u64,
}

pub enum OperationId {
    Convert, Compress, ChangeBitrate, Resize, Crop, Rotate, RemoveMetadata,
    Trim, ExtractAudio, ExtractFrames, RemoveAudio, Inspect,
    Merge, Split, OrganizePdf, ExtractPages, CreateArchive, ExtractArchive,
    Rename, FindDuplicates,
}

pub struct Capability {
    pub operation: OperationId,
    pub label: &'static str,
    pub icon: &'static str,
    pub loss: LossClass,
}
pub enum WheelCategory {
    Conversion,      // Shift + Drag
    ProcessingTools, // Ctrl + Drag
    FileActions,     // Alt + Drag
}

pub enum WheelAction {
    Convert(ConvertFormat),
    Tool(OperationId),
    FileAction(FileManagementAction),
    More,
}

pub struct WheelItem {
    pub action: WheelAction,
    pub label: &'static str,
    pub icon: &'static str,
    pub loss: LossClass,
    pub description: &'static str,
}

pub trait CapabilityProvider: Send + Sync {
    fn capabilities(&self, selection: &[DetectedFile]) -> Vec<Capability>;
}

pub struct JobRequest {
    pub id: JobId,
    pub operation: OperationId,
    pub inputs: Vec<PathBuf>,
    pub output: OutputSpec,
    pub options: OperationOptions,
}

pub trait Backend: Send + Sync {
    fn supports(&self, request: &JobRequest) -> bool;
    fn execute(&self, request: JobRequest, context: JobContext) -> JobResult;
}

pub trait OutputValidator: Send + Sync {
    fn validate(&self, output: &Path, expected: &ExpectedOutput) -> Result<(), ValidationError>;
}
```

`OperationOptions` is a tagged enum with operation-specific value types. UI code may construct it but may not weaken validation. Every backend returns typed `JobError` values; stderr is diagnostic data, not the public error contract.

## Required invariants

1. Read type signatures from bounded file headers; extension is only a hint. A wheel is offered only when every selected file has the same detected format (`selection_formats_compatible`: same kind and canonical content MIME, with aliases such as JPG/JPEG and TIF/TIFF folded together, and the extension compared only for generic `text/plain`). Mixed formats, even within one kind, and multi-file selections whose format cannot be established receive no wheel in any category; a single file always keeps its file actions. `wheel_items_for_category` is the one catalog boundary all frontends use.
2. Inputs are read-only. A job stages output in a hidden sibling on the destination filesystem, validates it, then publishes with no-clobber semantics. Cancellation or failure removes staging data.
3. Engine paths come only from `EngineBundle::from_install_root` / `EngineBundle::open`, which verify SHA-256, ELF identity, private `$ORIGIN` RPATHs, SONAMEs, ancestors, and resource trees (see `docs/PACKAGING.md`). Missing or unverified engines fail closed. Child processes run without a shell or `PATH`, with `env_clear`, a private 0700 `TMPDIR`/`HOME`/XDG root, rlimits, their own process group, and (Linux x86-64) a seccomp filter denying IP sockets and `io_uring`.
4. Scheduler concurrency is bounded by persisted settings. Each job has a cancellation token and immutable request. Progress is monotonic and never implies success.
5. Success is emitted only after semantic validation: image decode and dimensions, FFprobe stream/container checks, `lopdf` PDF reopen and page-count checks, or archive re-open and entry audit.
6. Archive extraction rejects absolute paths, `..`, Windows prefixes, device nodes, links, duplicate normalized names, and quota overruns before publication.
7. Organizer state is a manifest of immutable source pages. Undo and redo replace manifests; sources are never modified. Export is structural through `lopdf`.
8. Configuration is local TOML written atomically. History is local, bounded, and may be disabled. There is no telemetry, account, upload, or network processing. The X11 tray daemon observes only modifier/button state, pointer coordinates, XFixes selection ownership, and XDND protocol messages; it never opens `/dev/input`, grabs global input, or records key content.

## Platform boundary

Core and engine crates accept `Path` values and callbacks; they do not import GTK, D-Bus, X11, Wayland, or Linux-only filesystem APIs. `entropy-app` owns file dialogs, drag-and-drop, notifications, shortcuts, monitor geometry, and desktop files. Architecture boundaries within `entropy-app`:
- **Processing Core & Engine Adapters**: Subprocess execution and job queueing; headless, isolated, and completely decoupled from UI widgets.
- **Controllers**: State models for selection (`SelectionModel`), job status (`StatusModel`), and background notification (`NotificationController`).
- **Radial Wheel Component (`wheel.rs`)**: Unified rendering, bundled symbolic icons, category switching, and wedge math shared by all overlay entry points.
- **X11 Trigger and XDND Destination (`desktop_trigger/`)**: Idle XFixes detection, bounded state sampling, active Copy-only drop destination, strict URI/path validation, and terminal-state cleanup.
- **Overlay (`overlay.rs`)**: Cursor-centered transient wheel for active drags and a preselected frameless wheel for file-manager actions.
- **Desktop Integration (`platform.rs`)**: Stable AppDir/AppImage launcher resolution, autostart, Dolphin ServiceMenu, and Nautilus script generation.

Linux process-group cancellation is behind an engine adapter; future Windows and macOS adapters implement the same cancellation contract.

X11 behavior is covered in isolated Xvfb sessions with a controlled XDND source and real Dolphin; live Plasma verification remains a manual device check. The retained GTK frontend still uses explicit-path actions on Wayland.

### Experimental Wayland drag-to-wheel

Tauri selects its Wayland path at runtime, leaving X11 unchanged. The Ubuntu package installs a system socket at `/run/entropy-input/input.sock`. A connection activates a sandboxed `entropy-input` service under a dedicated account with read-only evdev access; the package does not grant desktop users raw input access. The helper checks the Unix peer UID against logind's active `seat0` session. It reads devices only with an authenticated client, disconnects when that UID loses the seat, and exits after a short idle period.

The helper filters evdev events to modifier states and left-button drag gestures. The bounded, versioned socket protocol carries capabilities, modifier states, drag starts and releases; Entropy sends the drag threshold. File paths still travel only through the compositor's drag-and-drop protocol. Any local process under the active UID can connect and receive the same filtered events, not raw input. After upgrading from the old udev-based package, reboot to clear its previous device access.

On drag start, Entropy shows transparent per-monitor GTK 3 drop targets. It uses layer-shell when the compositor supports it and a best-effort, non-focusing fullscreen target on GNOME. GTK negotiates Copy-only `text/uri-list` drops; Rust validates the paths and hit-tests the wheel. The wheel renders on a separate click-through surface. Release, helper disconnect, or a watchdog deadline hides the overlays. The watchdog expires after 5 seconds of inactivity or 15 seconds total.

GTK 3 cannot restrict the actions it advertises on `wl_data_offer`, and GNOME/Mutter lets a held Shift or Alt force Move or Ask, so Entropy runs the job for any drop on a wheel slice but finishes the drop as successful only when the negotiated action is Copy; every other action finishes as failed with no delete, so the source never removes the original.

When modifier events are unavailable, hovering a category tab during an active drag switches to that category after the configured delay. If the compositor or helper cannot provide drag-to-wheel, the tray, settings, Dolphin ServiceMenu and Nautilus actions still work. The standalone AppImage installs no system helper and falls back to explicit file-manager actions on Wayland. Modifier-only selection hold is not supported on Wayland. Desktop testing is pending.

Hyprland ignores XDG autostart and, during a layer surface's open animation, reports drag coordinates relative to the moving surface; the first drag motion it reports on entering a surface carries the surface centre. Entropy therefore anchors the wheel only from real motion events and keeps one marked block in an existing Hyprland config: in a Lua config it disables animations for `entropy-*` layer surfaces, and in either config syntax it starts the daemon while Launch at login is on. Entropy never creates a Hyprland config and leaves everything outside its block unchanged.

## Critical path
1. Domain values, detection, capabilities, settings, and organizer model.
2. X11 file-manager drag destination and modifier-switched radial wheel (Shift = Conversion, Ctrl = Tools, Alt = Actions).
3. Output transaction, bundle locator, process runner, scheduler, and job history.
4. Working image, media, PDF, and archive backends with validators.
5. Organizer UI and thumbnail worker over the manifest model.
6. Standalone AppImage and AppDir distribution, desktop integration, security audit, and measurement.

See [`docs/DESKTOP_INTEGRATION.md`](DESKTOP_INTEGRATION.md) for full Linux Wayland/X11 DND protocol analysis.
