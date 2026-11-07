# Entropy architecture

## Decision

Entropy uses Rust 2024 with GTK 4.14 and libadwaita 1.5 for Ubuntu 24.04. GTK wins over Qt 6.4 on this target because Ubuntu ships GTK in `main`, gtk4-rs exposes the custom snapshot and event-controller APIs needed by the radial wheel without a C++/QML boundary, and the runtime is already part of the default GNOME desktop. Qt remains a valid future frontend option, but it is not part of the core.

GTK and libadwaita are normal desktop runtime requirements. Every file-processing engine is private application data and is resolved by absolute path from the installation root. Entropy never searches `PATH` for an engine.

Wayland and modern Linux desktop security boundaries do not permit arbitrary global pointer inspection, cross-application drag payload snooping, or unprivileged top-level positioning. Evaluated against the observed host environment (KDE Plasma 5.27.11, KWin 5.27.11, Dolphin 23.08.5 on X11; Wayland untested), there is no supported or safe portable integration for global modifier-drag interception across desktop environments, and unsafe snooping is prohibited by product constraints. The supported architecture implements Outcome B: native desktop file manager action (KIO ServiceMenu / Nautilus script) launching a dedicated frameless preselected radial overlay (`entropy --overlay --wheel <category> -- <paths...>`), while in-app drag-and-drop handles modifier dragging natively over Entropy's own surfaces. (Note: End-to-end overlay and Dolphin runtime verification remains pending orchestrator verification.)

## Workspace

- `entropy-core`: platform-independent file detection, capability registry, operation values, configuration, and organizer document model.
- `entropy-engine`: platform-independent scheduling plus in-process image/archive/PDF implementations; absolute-path adapters for bundled FFmpeg, FFprobe, QPDF, and Ghostscript. PDFium is represented in the package manifest but has no runtime adapter call.
- `entropy-app`: GTK/libadwaita UI and Linux desktop adapters. No processing algorithms live here.

Only these three crates are allowed initially. A new crate requires a demonstrated build or ownership boundary.

## Stable domain interfaces

```rust
pub enum FileKind { Image, Video, Audio, Pdf, Archive, Directory, Unknown }

pub struct DetectedFile {
    pub path: PathBuf,
    pub kind: FileKind,
    pub mime: String,
    pub size: u64,
}

pub enum OperationId {
    Convert, Compress, Resize, Crop, Rotate, RemoveMetadata,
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

1. Read type signatures from bounded file headers; extension is only a hint. Mixed selections receive the intersection of per-file capabilities.
2. Inputs are read-only. A job stages output in a hidden sibling on the destination filesystem, validates it, then publishes with no-clobber semantics. Cancellation or failure removes staging data.
3. Engine paths come only from `EngineBundle::from_install_root`. Missing or wrong-version engines fail closed. Child processes receive explicit argument vectors and a minimal environment; no shell is involved.
4. Scheduler concurrency is bounded by persisted settings. Each job has a cancellation token and immutable request. Progress is monotonic and never implies success.
5. Success is emitted only after semantic validation: image decode and dimensions, FFprobe stream/container checks, `lopdf` PDF reopen and page-count checks, or archive re-open and entry audit.
6. Archive extraction rejects absolute paths, `..`, Windows prefixes, device nodes, links, duplicate normalized names, and quota overruns before publication.
7. Organizer state is a manifest of immutable source pages. Undo and redo replace manifests; sources are never modified. Export is structural through `lopdf`.
8. Configuration is local TOML written atomically. History is local, bounded, and may be disabled. There is no telemetry, account, upload, network processing, or global-input daemon. A short-lived UI timer polls only the in-process job service while work is active.

## Platform boundary

Core and engine crates accept `Path` values and callbacks; they do not import GTK, D-Bus, X11, Wayland, or Linux-only filesystem APIs. `entropy-app` owns file dialogs, drag-and-drop, notifications, shortcuts, monitor geometry, and desktop files. Architecture boundaries within `entropy-app`:
- **Processing Core & Engine Adapters**: Subprocess execution and job queueing; headless, isolated, and completely decoupled from UI widgets.
- **Controllers**: State models for selection (`SelectionModel`), job status (`StatusModel`), and background notification (`NotificationController`).
- **Radial Wheel Component**: Unified rendering and wedge math (`RadialWheel`), shared between the main window and overlay.
- **Preselected Radial Overlay (`overlay.rs`)**: Standalone frameless window presenting contextual actions for preselected file paths, dismissible via Escape/focus loss.
- **Desktop Integration (`platform.rs`)**: ServiceMenu (`~/.local/share/kio/servicemenus/entropy.desktop`) installer and Nautilus script generator.

Linux process-group cancellation is behind an engine adapter; future Windows and macOS adapters implement the same cancellation contract.

Wayland status: Observed host environment was Plasma 5.27.11 / X11. Native Wayland execution remains explicitly untested for global compositor hooks, though standard in-app GTK4 drop targets function portably across both display protocols. End-to-end desktop file manager and overlay runtime verification is pending completion by the orchestrator.
## Critical path
1. Domain values, detection, capabilities, settings, and organizer model.
2. In-app modifier-driven drag radial wheel (Shift = Conversion, Ctrl = Tools, Alt = Actions).
3. Output transaction, bundle locator, process runner, scheduler, and job history.
4. Working image, media, PDF, and archive backends with validators.
5. Organizer UI and thumbnail worker over the manifest model.
6. Standalone AppImage and AppDir distribution, desktop integration, security audit, and measurement.

See [`docs/DESKTOP_INTEGRATION.md`](DESKTOP_INTEGRATION.md) for full Linux Wayland/X11 DND protocol analysis.
