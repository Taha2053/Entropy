# Entropy architecture

## Decision

Entropy is a Rust 2024 workspace with a Tauri v2 presentation layer: React 19, Tailwind 4 and shadcn-style controls render in the platform WebView (WebKitGTK 4.1 on Ubuntu 24.04, WebView2 on Windows) over the Rust processing core. Embedded browser runtimes (Electron, bundled Chromium) are not used. Rust is pinned to 1.97 by `rust-toolchain.toml`. The former GTK 4 frontend is archived on branch `gtk-frontend-archive`.

The WebView is presentation only. Conversion logic, engines, file handling, settings semantics and the desktop gesture state machines stay in Rust; the renderer never receives paths it could use to choose an action.

Every file-processing engine is private application data and is resolved by absolute path from the installation root. Entropy never searches `PATH` for an engine.

KDE Plasma / X11 supports the signature drag gesture through an active XDND v5 destination, not passive payload observation. XFixes reports `XdndSelection` owner changes; button-1 state and pointer motion establish a drag; an override-redirect `XdndAware` window maps under the cursor before Dolphin resolves its target. The destination accepts only `text/uri-list`, negotiates Copy exclusively, validates every local filesystem object, and unmaps on every terminal state. Shift, Ctrl, and Alt state selects the wheel category without reading key content.

On XRes 1.2 servers, the XDND adapter identifies the source's local process and
ignores drags owned by Entropy before mapping the destination. Internal page
reordering must not be intercepted by the global wheel. This is source
eligibility, not a change to the hold/release state machines or Copy-only drop
negotiation; Windows already limits drag-origin probing to Explorer surfaces.

## Workspace

| Crate | Responsibility |
|---|---|
| `entropy-core` | Platform-independent file detection, capability registry, wheel catalog and geometry, operation values, configuration, organizer document model. |
| `entropy-engine` | Platform-independent scheduling plus in-process image/archive/PDF/document/spreadsheet/subtitle implementations; absolute-path adapters for the bundled FFmpeg, FFprobe, QPDF (optional), Ghostscript, jpegtran, heif-dec/heif-enc, bsdtar and LibreOffice. `BackendRegistry::REQUIRED_ENGINES` lists every engine except QPDF and PDFium. PDFium is represented in the package manifest but has no runtime adapter call. |
| `entropy-desktop` | Shared processing bridge, selection detection (AT-SPI, Explorer), private bundle location, native X11/Windows trigger adapters (XFixes/XDND, click-and-hold state machines), file actions, sharing, launcher/autostart/service-menu integration. May use desktop APIs behind platform guards; imports no UI toolkit. |
| `entropy-tauri` | Tauri v2 windows, tray, scoped commands, native adapters (clipboard, dialogs, shelf, notifications, sound, Wayland overlays) and the React/Tailwind frontend in `crates/entropy-tauri/ui`. Reuses the website's glass components and assets; see root [`DESIGN.md`](../DESIGN.md) and `design-tokens.json`. |
| `entropy-input` | Wayland input helper: a socket-activated system service running as user `entropy-input`, authenticated through logind (see below). |

Engine modules at a glance (`crates/entropy-engine/src`): `bundle` (verified bundle inventory), `process` (containment), `scheduler`, `registry`, `output` (staging and publication); `image_backend/`, `media/`, `pdf/` and `archive/` are directories of submodules; `office*`, `heif`, `spreadsheet_backend`, `subtitle_backend`, `slide_backend` and `document_*` hold the remaining families.

No new crate is added without a demonstrated build or ownership boundary. `entropy-core` and `entropy-engine` remain independent of UI frameworks and desktop APIs. Native gesture state machines are shared rather than rewritten in JavaScript.

The Tauri file-action adapters call the bounded `entropy-desktop::file_ops` routines and native terminal launcher (Copy/Duplicate/Move algorithms, collision handling, budgets and cross-device Move behavior live there).

Launcher resolution, autostart overrides, desktop service-menu generation and Windows registry integration live in `entropy-desktop::platform`. Settings read the native startup state at startup. Only a changed login preference edits its OS entry, so unrelated saves do not replace an existing installed launcher.

Explicit launches go through `entropy-desktop::launch`. The Tauri daemon forwards native argv and the caller's working directory through a bounded local socket/named pipe, without UTF-8 conversion. Frames cap at 4 MiB with a three-second I/O budget. Linux authenticates both peers by effective UID; Windows namespaces by SID/session, restricts the pipe DACL and verifies the server owner. Explorer batching reuses the original coalescer and quiet period.

Explicit wheel sessions use an opaque token and native selection/hit testing.
Only these sessions take focus; modifier/drag sessions remain passive. The
committed renderer acknowledges readiness before an explicit window is shown.
Paths never round-trip through the renderer to choose an action.

Default launches open Welcome until onboarding is completed, Settings afterwards.
Explicit daemon launches stay windowless. The X11 wheel window's native surface is
realized at startup without mapping or focusing it; the first trigger reuses that
surface rather than paying first-show realization cost.

Finished job notifications are delivered through its native SDK from the backend event bridge, honoring
the saved enable flag. Notification preparation failures use the existing status
channel; actual delivery is asynchronous. No notification IPC permission is
granted to frontend windows.
Essential action-error notifications remain enabled independently of optional
job-result notifications.

The processing event bridge blocks on its bounded channel after engine
initialization; it does not poll at idle. Shutdown cancels running jobs.

History output access uses bounded native job-ID/output-index references.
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
Native code parses the saved GTK-style accelerator string schema and owns remembered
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
Copy-only OS drags. GTK 3 (under WebKitGTK) consumes the physical release during a native drag, so
drag-end clears the originating WebView's local press outside its content before
accepting another click. This dispatch never changes global pointer/button state
or the desktop gesture state machines. Shelf close clears its model and hides
the reusable utility window.

Tauri editors keep input paths in native sessions. Their commands require the
dedicated window label and session ID; renderers receive display metadata,
opaque page IDs and bounded preview bytes. Image edits reuse typed engine
options. The PDF organizer reuses `OrganizerDocument`, structural exports and
the isolated parser. The binary handles PDF-worker mode before starting any GUI.

Image previews are EXIF-oriented RGBA with a maximum edge of 1400 pixels. PDF
previews are bounded to 160×208 and 32 MiB per PNG; native and browser encoded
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

Core and engine crates accept `Path` values and callbacks; they do not import Tauri, GTK, D-Bus, X11, Wayland, or Linux-only filesystem APIs. `entropy-desktop` and `entropy-tauri` own file dialogs, drag-and-drop, notifications, shortcuts, monitor geometry and desktop files:

- **Processing bridge** (`entropy-desktop::processing`): subprocess execution and job queueing; headless and decoupled from any UI.
- **Wheel** (`entropy-core::wheel`, `entropy-tauri::wheel`): one catalog, category switching and wedge math; the renderer draws it and logical selection is independent of animation.
- **X11 trigger and XDND destination** (`entropy-desktop::desktop_trigger`): idle XFixes detection, bounded state sampling, active Copy-only drop destination, strict URI/path validation, terminal-state cleanup.
- **Desktop integration** (`entropy-desktop::platform`): launcher resolution, autostart, Dolphin ServiceMenu and Nautilus script generation.

Linux process-group cancellation is behind an engine adapter; Windows uses a job object (`win_job.rs`) under the same cancellation contract.

X11 behavior is covered in isolated Xvfb sessions with a controlled XDND source and real Dolphin; live Plasma verification remains a manual device check. Wayland uses explicit-path actions plus the experimental helper below.

### Experimental Wayland drag-to-wheel

Tauri selects its Wayland path at runtime, leaving X11 unchanged. The Ubuntu package installs a system socket at `/run/entropy-input/input.sock`. A connection activates a sandboxed `entropy-input` service under a dedicated account with read-only evdev access; the package does not grant desktop users raw input access. The helper checks the Unix peer UID against logind's active `seat0` session. It reads devices only with an authenticated client, disconnects when that UID loses the seat, and exits after a short idle period.

The helper filters evdev events to modifier states and left-button drag gestures. The bounded, versioned socket protocol carries capabilities, modifier states, drag starts and releases; Entropy sends the drag threshold. File paths still travel only through the compositor's drag-and-drop protocol. Any local process under the active UID can connect and receive the same filtered events, not raw input. After upgrading from the old udev-based package, reboot to clear its previous device access.

On drag start, Entropy shows transparent per-monitor GTK 3 drop targets (the WebKitGTK toolkit). It uses layer-shell when the compositor supports it and a best-effort, non-focusing fullscreen target on GNOME. GTK negotiates Copy-only `text/uri-list` drops; Rust validates the paths and hit-tests the wheel. The wheel renders on a separate click-through surface. Release, helper disconnect, or a watchdog deadline hides the overlays. The watchdog expires after 5 seconds of inactivity or 15 seconds total.

GTK 3 cannot restrict the actions it advertises on `wl_data_offer`, and GNOME/Mutter lets a held Shift or Alt force Move or Ask, so Entropy runs the job for any drop on a wheel slice but finishes the drop as successful only when the negotiated action is Copy; every other action finishes as failed with no delete, so the source never removes the original.

When modifier events are unavailable, hovering a category tab during an active drag switches to that category after the configured delay. If the compositor or helper cannot provide drag-to-wheel, the tray, settings, Dolphin ServiceMenu and Nautilus actions still work. Modifier-only selection hold is not supported on Wayland. Desktop testing is pending.

Hyprland ignores XDG autostart and, during a layer surface's open animation, reports drag coordinates relative to the moving surface; the first drag motion it reports on entering a surface carries the surface centre. Entropy therefore anchors the wheel only from real motion events and keeps one marked block in an existing Hyprland config: in a Lua config it disables animations for `entropy-*` layer surfaces, and in either config syntax it starts the daemon while Launch at login is on. Entropy never creates a Hyprland config and leaves everything outside its block unchanged.

## Critical path
1. Domain values, detection, capabilities, settings, and organizer model.
2. X11 file-manager drag destination and modifier-switched radial wheel (Shift = Conversion, Ctrl = Tools, Alt = Actions).
3. Output transaction, bundle locator, process runner, scheduler, and job history.
4. Working image, media, PDF, and archive backends with validators.
5. Organizer window and thumbnail worker over the manifest model.
6. Ubuntu `.deb` and Windows NSIS packaging, desktop integration, security audit, and measurement.

See [`docs/DESKTOP_INTEGRATION.md`](DESKTOP_INTEGRATION.md) for full Linux Wayland/X11 DND protocol analysis.
