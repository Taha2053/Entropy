//! Process runner for bundled private engines.
//!
//! Enforces:
//! - Absolute verified paths from `EngineBundle` (never queries `PATH`)
//! - Direct argument vector execution without shell invocation
//! - Environment scrubbing with `env_clear` and safe variable injection
//! - Bounded stdout and stderr capture
//! - Process group creation (`setsid`) and cancellation with `SIGTERM` then `SIGKILL`
//! - FFmpeg progress parsing
//! - Automatic temporary directory cleanup

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use entropy_core::jobs::JobProgress;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::sync::CancellationToken;

use crate::EngineError;
use crate::bundle::{EngineBundle, EngineKind};

/// Maximum stdout/stderr bytes captured in memory before truncation (16 MiB).
pub const MAX_PROCESS_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROGRESS_LINE_BYTES: usize = 64 * 1024;
const DEFAULT_WALL_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
#[cfg(unix)]
const MAX_ADDRESS_SPACE_BYTES: libc::rlim_t = 16 * 1024 * 1024 * 1024;
const MAX_OUTPUT_FILE_BYTES: u64 = 64 * 1024 * 1024 * 1024;

pub(crate) fn private_tempdir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

/// Specification for executing an engine process.
#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub engine: EngineKind,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub wall_timeout: Duration,
    pub output_file_limit: u64,
}

impl ProcessSpec {
    /// Create a new process specification for `engine` with argument list.
    pub fn new(engine: EngineKind, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        Self {
            engine,
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            wall_timeout: DEFAULT_WALL_TIMEOUT,
            output_file_limit: MAX_OUTPUT_FILE_BYTES,
        }
    }

    /// Append a single argument.
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Append multiple arguments.
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Set working directory.
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Override the wall-clock deadline for this operation.
    pub fn wall_timeout(mut self, timeout: Duration) -> Self {
        self.wall_timeout = timeout;
        self
    }

    /// Bound each output file while the engine writes it.
    pub fn output_file_limit(mut self, bytes: u64) -> Self {
        self.output_file_limit = bytes.min(MAX_OUTPUT_FILE_BYTES);
        self
    }
}

/// Output captured from a completed process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ProcessOutput {
    /// True if the process exited with status code 0.
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// Return stdout decoded lossily as UTF-8.
    pub fn stdout_string_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Return stderr decoded lossily as UTF-8.
    pub fn stderr_string_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Runner for child processes spawned from bundled engines.
#[derive(Debug)]
pub struct ProcessRunner {
    bundle: Arc<EngineBundle>,
}

impl ProcessRunner {
    /// Create a runner bound to the verified engine bundle.
    pub fn new(bundle: Arc<EngineBundle>) -> Self {
        Self { bundle }
    }

    /// Access the underlying engine bundle.
    pub fn bundle(&self) -> &EngineBundle {
        &self.bundle
    }

    /// Execute from synchronous backend code using the same process policy.
    pub fn run_blocking(
        &self,
        spec: ProcessSpec,
        cancellation: CancellationToken,
        progress: Option<tokio::sync::mpsc::Sender<JobProgress>>,
    ) -> Result<ProcessOutput, EngineError> {
        static RUNTIME: std::sync::LazyLock<Result<tokio::runtime::Runtime, std::io::Error>> =
            std::sync::LazyLock::new(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .thread_name("entropy-process-io")
                    .enable_all()
                    .build()
            });
        let runtime = RUNTIME.as_ref().map_err(|error| {
            EngineError::Io(std::io::Error::new(error.kind(), error.to_string()))
        })?;
        let execute = || runtime.block_on(self.run(spec, cancellation, progress));
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(execute)
            }
            Ok(_) => std::thread::scope(|scope| {
                scope.spawn(execute).join().map_err(|_| {
                    EngineError::Io(std::io::Error::other("process execution thread panicked"))
                })?
            }),
            Err(_) => execute(),
        }
    }

    /// Execute the process specification under security invariants.
    pub async fn run(
        &self,
        spec: ProcessSpec,
        cancellation: CancellationToken,
        progress: Option<tokio::sync::mpsc::Sender<JobProgress>>,
    ) -> Result<ProcessOutput, EngineError> {
        // 1. Resolve executable path strictly from verified bundle (never PATH)
        let exe_path = self.bundle.path(spec.engine)?;
        if !exe_path.is_absolute() {
            return Err(EngineError::ManifestInvalid {
                path: exe_path.to_path_buf(),
                reason: "engine path is not absolute".to_string(),
            });
        }

        // 2. Setup temporary directory for safe TMPDIR cleanup
        let temp_dir = private_tempdir("entropy-process-").map_err(EngineError::Io)?;

        // 3. Configure command with direct argument vector (no shell)
        let mut cmd = tokio::process::Command::new(exe_path);
        if spec.engine == EngineKind::Ghostscript {
            // Disable cwd resource lookup before Ghostscript parses any input.
            cmd.args(["-P-", "-dSAFER"]);
        }
        cmd.args(&spec.args);

        // 4. Clear environment and inject only safe minimal variables
        cmd.env_clear();
        cmd.env("TZ", "UTC");
        cmd.env("OMP_NUM_THREADS", "2");
        cmd.env("OPENBLAS_NUM_THREADS", "2");
        cmd.env("RAYON_NUM_THREADS", "2");
        #[cfg(unix)]
        {
            cmd.env("LC_ALL", "C.UTF-8");
            cmd.env("LANG", "C.UTF-8");
            // Only directories of verified companion files participate in lookup.
            let mut library_dirs = self
                .bundle
                .library_paths()
                .filter_map(|path| path.parent())
                .collect::<Vec<_>>();
            library_dirs.sort_unstable();
            library_dirs.dedup();
            if !library_dirs.is_empty() {
                cmd.env(
                    "LD_LIBRARY_PATH",
                    std::env::join_paths(library_dirs).map_err(|error| {
                        EngineError::ManifestInvalid {
                            path: self.bundle.install_root().to_path_buf(),
                            reason: format!("invalid library search directory: {error}"),
                        }
                    })?,
                );
            }
            cmd.env("TMPDIR", temp_dir.path());
            cmd.env("HOME", temp_dir.path());
            cmd.env("XDG_CACHE_HOME", temp_dir.path().join("cache"));
            cmd.env("XDG_CONFIG_HOME", temp_dir.path().join("config"));
            cmd.env("XDG_DATA_HOME", temp_dir.path().join("data"));
        }
        #[cfg(windows)]
        {
            // Windows DLLs resolve from the engine's own directory first, then
            // System32. PATH is not set, so no foreign directory participates.
            // SystemRoot is required by Winsock, COM and the CRT.
            for name in ["SystemRoot", "windir", "SystemDrive"] {
                if let Some(value) = std::env::var_os(name) {
                    cmd.env(name, value);
                }
            }
            cmd.env("TEMP", temp_dir.path());
            cmd.env("TMP", temp_dir.path());
            cmd.env("USERPROFILE", temp_dir.path());
            cmd.env("APPDATA", temp_dir.path().join("AppData/Roaming"));
            cmd.env("LOCALAPPDATA", temp_dir.path().join("AppData/Local"));
        }
        cmd.env(
            "LIBHEIF_PLUGIN_PATH",
            self.bundle.install_root().join("lib/heif/plugins"),
        );
        if spec.engine == EngineKind::Ghostscript {
            let share = self.bundle.install_root().join("share/ghostscript");
            cmd.env(
                "GS_LIB",
                std::env::join_paths([
                    share.join("Resource/Init"),
                    share.join("Resource"),
                    share.join("Resource/Font"),
                    share.join("iccprofiles"),
                ])
                .map_err(|error| EngineError::Io(std::io::Error::other(error)))?,
            );
            cmd.env("GS_FONTPATH", share.join("Resource/Font"));
        }
        if spec.engine == EngineKind::LibreOffice {
            let program = self
                .bundle
                .install_root()
                .join("engines/libreoffice/program");
            #[cfg(unix)]
            {
                let fonts = self.bundle.install_root().join("share/entropy/fonts");
                let mut bootstrap = OsString::from("vnd.sun.star.pathname:");
                bootstrap.push(program.join("fundamentalrc"));
                cmd.env("URE_BOOTSTRAP", bootstrap);
                cmd.env("SAL_USE_VCLPLUGIN", "svp");
                cmd.env("FONTCONFIG_FILE", fonts.join("fonts.conf"));
                cmd.env("FONTCONFIG_PATH", fonts);
            }
            #[cfg(windows)]
            {
                let mut bootstrap = OsString::from("vnd.sun.star.pathname:");
                bootstrap.push(program.join("fundamental.ini"));
                cmd.env("URE_BOOTSTRAP", bootstrap);
            }
            cmd.env("SAL_DISABLE_OPENCL", "1");
        }
        cmd.current_dir(spec.cwd.as_deref().unwrap_or_else(|| temp_dir.path()));

        cmd.kill_on_drop(true);
        // 5. Isolate the process group and apply operation-specific hard ceilings.
        #[cfg(unix)]
        let file_limit = spec.output_file_limit.min(MAX_OUTPUT_FILE_BYTES) as libc::rlim_t;
        #[cfg(unix)]
        let cpu_limit = spec
            .wall_timeout
            .as_secs()
            .saturating_add(1)
            .min(DEFAULT_WALL_TIMEOUT.as_secs())
            .max(1) as libc::rlim_t;
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for (resource, limit) in [
                    (libc::RLIMIT_AS, MAX_ADDRESS_SPACE_BYTES),
                    (libc::RLIMIT_FSIZE, file_limit),
                    (libc::RLIMIT_NOFILE, 512),
                    (libc::RLIMIT_CPU, cpu_limit),
                    (libc::RLIMIT_CORE, 0),
                ] {
                    let limits = libc::rlimit {
                        rlim_cur: limit,
                        rlim_max: limit,
                    };
                    if libc::setrlimit(resource, &limits) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                restrict_processing_network()?;
                Ok(())
            });
        }
        #[cfg(windows)]
        cmd.creation_flags(crate::win_job::CREATION_FLAGS);

        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        // 6. Spawn child
        let mut child = cmd
            .spawn()
            .map_err(|source| EngineError::ProcessSpawnFailed {
                cmd: exe_path.to_path_buf(),
                source,
            })?;

        #[cfg(unix)]
        let mut containment = Containment::group(child.id().map(|p| p as i32));
        #[cfg(windows)]
        let mut containment = {
            let process = child
                .raw_handle()
                .ok_or_else(|| EngineError::Io(std::io::Error::other("engine exited at spawn")))?;
            match Containment::job(
                process,
                &crate::win_job::JobLimits {
                    process_memory_bytes: 16 * 1024 * 1024 * 1024,
                    cpu_seconds: spec
                        .wall_timeout
                        .as_secs()
                        .saturating_add(1)
                        .min(DEFAULT_WALL_TIMEOUT.as_secs()),
                },
            ) {
                Ok(containment) => containment,
                Err(error) => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return Err(EngineError::Io(error));
                }
            }
        };

        let stdout_pipe = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");

        // 7. Concurrent bounded stream reading and progress parsing
        let is_ffmpeg = spec.engine == EngineKind::Ffmpeg;
        let progress_for_reader = progress.clone();

        let readers = async {
            tokio::join!(
                drain_process_output(stdout_pipe, is_ffmpeg, progress_for_reader),
                drain_process_output(stderr_pipe, is_ffmpeg, progress),
            )
        };
        tokio::pin!(readers);

        // Output readers stay in this future: aborting it closes their pipes immediately.
        // The group guard also runs on abortion/runtime shutdown, without needing Tokio.
        let result = {
            let execution = async {
                let wait = async {
                    let status = child.wait().await;
                    // Close descendant-held pipes once the leader exits.
                    containment.kill();
                    status
                };
                let (status, (stdout, stderr)) = tokio::join!(wait, &mut readers);
                let status = status.map_err(EngineError::Io)?;
                if !status.success() {
                    return Err(EngineError::ProcessFailed {
                        status,
                        stderr: String::from_utf8_lossy(&stderr).into_owned(),
                    });
                }
                Ok(ProcessOutput {
                    status,
                    stdout,
                    stderr,
                })
            };
            tokio::pin!(execution);
            tokio::select! {
                _ = cancellation.cancelled() => {
                    containment.kill();
                    Err(EngineError::ProcessCancelled)
                }
                _ = tokio::time::sleep(spec.wall_timeout) => {
                    containment.kill();
                    Err(EngineError::ProcessLimitExceeded { limit: "wall-clock" })
                }
                result = &mut execution => result,
            }
        };
        // The execution future's mutable child borrow has ended. Reap the leader
        // before returning cancellation/timeout (drop remains the abort fallback).
        if matches!(
            result,
            Err(EngineError::ProcessCancelled | EngineError::ProcessLimitExceeded { .. })
        ) {
            let _ = child.wait().await;
        }
        containment.disarm();
        result
    }
}

/// Kills an engine's whole process tree when dropped or on [`Self::kill`].
///
/// Unix: the engine leads its own session/process group. Windows: the engine
/// runs in a dedicated Job Object (see `win_job`). A synchronous fallback is
/// essential: an aborted future cannot await cleanup.
pub(crate) struct Containment {
    #[cfg(unix)]
    group: Option<i32>,
    #[cfg(windows)]
    job: Option<crate::win_job::Job>,
}

impl Containment {
    #[cfg(unix)]
    pub(crate) fn group(leader: Option<i32>) -> Self {
        Self { group: leader }
    }

    /// Adopt a process spawned with `win_job::CREATION_FLAGS`.
    #[cfg(windows)]
    pub(crate) fn job(
        process: std::os::windows::io::RawHandle,
        limits: &crate::win_job::JobLimits,
    ) -> std::io::Result<Self> {
        let job = crate::win_job::Job::new(limits)?;
        job.adopt_and_resume(process)?;
        Ok(Self { job: Some(job) })
    }

    pub(crate) fn kill(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.group {
            // Kill descendants even when the group leader already exited.
            unsafe {
                libc::kill(-pid, libc::SIGTERM);
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }

    /// The engine finished normally; nothing is left to kill.
    pub(crate) fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.group = None;
        }
        #[cfg(windows)]
        {
            // Closing the job still kills stray descendants (KILL_ON_JOB_CLOSE),
            // which is the desired end state after a normal exit.
            self.job = None;
        }
    }
}

impl Drop for Containment {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Spawn the isolated PDF parser worker under hard limits and contain it.
pub(crate) fn spawn_pdf_worker(
    command: &mut std::process::Command,
) -> std::io::Result<(std::process::Child, Containment)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for (resource, limit) in [
                    (libc::RLIMIT_AS, 1024 * 1024 * 1024),
                    (libc::RLIMIT_CPU, 30),
                    (libc::RLIMIT_FSIZE, 512 * 1024 * 1024),
                    (libc::RLIMIT_CORE, 0),
                ] {
                    let limits = libc::rlimit {
                        rlim_cur: limit,
                        rlim_max: limit,
                    };
                    if libc::setrlimit(resource, &limits) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                restrict_processing_network()?;
                Ok(())
            });
        }
        let child = command.spawn()?;
        let containment = Containment::group(Some(child.id() as i32));
        Ok((child, containment))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::win_job::CREATION_FLAGS);
        let mut child = command.spawn()?;
        match Containment::job(
            child.as_raw_handle(),
            &crate::win_job::JobLimits {
                process_memory_bytes: 1024 * 1024 * 1024,
                cpu_seconds: 30,
            },
        ) {
            Ok(containment) => Ok((child, containment)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }
}

/// Processing children may use local IPC, never IP sockets or io_uring bypasses.
/// This is not a filesystem sandbox. The filter survives engine helper execs.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn restrict_processing_network() -> std::io::Result<()> {
    const LOAD: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    const EQ: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    const GE: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    const RET: u16 = (libc::BPF_RET | libc::BPF_K) as u16;
    const fn instruction(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
        libc::sock_filter { code, jt, jf, k }
    }
    let filter = [
        instruction(LOAD, 0, 0, 4),         // seccomp_data.arch
        instruction(EQ, 1, 0, 0xc000_003e), // AUDIT_ARCH_X86_64
        instruction(RET, 0, 0, libc::SECCOMP_RET_KILL_PROCESS),
        instruction(LOAD, 0, 0, 0),         // seccomp_data.nr
        instruction(GE, 0, 1, 0x4000_0000), // Reject the x32 syscall ABI.
        instruction(RET, 0, 0, libc::SECCOMP_RET_KILL_PROCESS),
        instruction(EQ, 0, 1, libc::SYS_io_uring_setup as u32),
        instruction(RET, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        instruction(EQ, 1, 0, libc::SYS_socket as u32),
        instruction(EQ, 0, 3, libc::SYS_socketpair as u32),
        instruction(LOAD, 0, 0, 16), // seccomp_data.args[0], socket domain
        instruction(EQ, 1, 0, libc::AF_UNIX as u32),
        instruction(RET, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        instruction(RET, 0, 0, libc::SECCOMP_RET_ALLOW),
    ];
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_ptr().cast_mut(),
    };
    unsafe {
        // Do not leak a GUI/desktop socket into the engine's descriptor table.
        if libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        ) == -1
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
            || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) == -1
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(all(unix, not(all(target_os = "linux", target_arch = "x86_64"))))]
fn restrict_processing_network() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "processing network confinement requires Linux x86-64",
    ))
}

async fn drain_process_output<R>(
    mut reader: R,
    parse_ffmpeg_progress: bool,
    progress: Option<tokio::sync::mpsc::Sender<JobProgress>>,
) -> Vec<u8>
where
    R: AsyncRead + Unpin,
{
    let mut captured = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut partial_line = Vec::with_capacity(256);
    let mut discarding_line = false;
    let mut tracker = parse_ffmpeg_progress.then(FfmpegProgressTracker::new);

    loop {
        let read = match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if captured.len() < MAX_PROCESS_OUTPUT_BYTES {
            let available = MAX_PROCESS_OUTPUT_BYTES - captured.len();
            captured.extend_from_slice(&chunk[..read.min(available)]);
        }

        if let Some(tracker) = tracker.as_mut() {
            for &byte in &chunk[..read] {
                if byte == b'\n' {
                    if !discarding_line {
                        let line = String::from_utf8_lossy(&partial_line);
                        if let Some(update) = tracker.feed_line(&line)
                            && let Some(sender) = &progress
                        {
                            let _ = sender.try_send(update);
                        }
                    }
                    partial_line.clear();
                    discarding_line = false;
                } else if !discarding_line {
                    if partial_line.len() < MAX_PROGRESS_LINE_BYTES {
                        partial_line.push(byte);
                    } else {
                        partial_line.clear();
                        discarding_line = true;
                    }
                }
            }
        }
    }

    if let Some(tracker) = tracker.as_mut()
        && !discarding_line
        && !partial_line.is_empty()
    {
        let line = String::from_utf8_lossy(&partial_line);
        if let Some(update) = tracker.feed_line(&line)
            && let Some(sender) = &progress
        {
            let _ = sender.try_send(update);
        }
    }
    captured
}

// ---------------------------------------------------------------------------
// FFmpeg Progress Parser
// ---------------------------------------------------------------------------

/// Parses progress lines from FFmpeg `-progress pipe:...` and stderr status lines.
#[derive(Debug, Clone)]
pub struct FfmpegProgressTracker {
    last_fraction: f64,
    last_frame: u64,
    total_frames: Option<u64>,
    total_duration_us: Option<u64>,
}

impl Default for FfmpegProgressTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FfmpegProgressTracker {
    pub fn new() -> Self {
        Self {
            last_fraction: 0.0,
            last_frame: 0,
            total_frames: None,
            total_duration_us: None,
        }
    }

    pub fn set_total_frames(&mut self, total: u64) {
        self.total_frames = Some(total);
    }

    pub fn set_total_duration_us(&mut self, us: u64) {
        self.total_duration_us = Some(us);
    }

    /// Feed a line from stdout or stderr and return monotonic progress if changed.
    pub fn feed_line(&mut self, line: &str) -> Option<JobProgress> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }

        // Check key=value lines
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            match key {
                "frame" => {
                    if let Ok(f) = val.parse::<u64>() {
                        self.last_frame = f.max(self.last_frame);
                        let fraction = if let Some(total) = self.total_frames {
                            if total > 0 {
                                (self.last_frame as f64 / total as f64).clamp(0.0, 1.0)
                            } else {
                                self.last_fraction
                            }
                        } else {
                            self.last_fraction
                        };
                        self.last_fraction = fraction.max(self.last_fraction);
                        return Some(JobProgress {
                            completed_items: self.last_frame,
                            total_items: self.total_frames.unwrap_or(0),
                            fraction: self.last_fraction,
                            current_item: Some(format!("frame {}", self.last_frame)),
                        });
                    }
                }
                "out_time_us" => {
                    if let Ok(us) = val.parse::<u64>() {
                        let fraction = if let Some(total_us) = self.total_duration_us {
                            if total_us > 0 {
                                (us as f64 / total_us as f64).clamp(0.0, 1.0)
                            } else {
                                self.last_fraction
                            }
                        } else {
                            self.last_fraction
                        };
                        self.last_fraction = fraction.max(self.last_fraction);
                        let secs = us / 1_000_000;
                        return Some(JobProgress {
                            completed_items: secs,
                            total_items: self.total_duration_us.map(|u| u / 1_000_000).unwrap_or(0),
                            fraction: self.last_fraction,
                            current_item: Some(format!("{}s", secs)),
                        });
                    }
                }
                "progress" if val == "end" => {
                    self.last_fraction = 1.0;
                    return Some(JobProgress {
                        completed_items: self.total_frames.unwrap_or(self.last_frame),
                        total_items: self.total_frames.unwrap_or(self.last_frame),
                        fraction: 1.0,
                        current_item: Some("complete".to_string()),
                    });
                }
                _ => {}
            }
        }

        // Standard FFmpeg stderr line e.g. "frame=  123 fps= 24 q=28.0 size=   1024kB time=00:00:05.00 bitrate= 123.4kbits/s speed=1.5x"
        if line.starts_with("frame=") || line.contains(" time=") {
            if let Some(pos) = line.find("frame=") {
                let rest = &line[pos + 6..].trim_start();
                let num_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(f) = num_str.parse::<u64>() {
                    self.last_frame = f.max(self.last_frame);
                }
            }
            return Some(JobProgress {
                completed_items: self.last_frame,
                total_items: self.total_frames.unwrap_or(0),
                fraction: self.last_fraction,
                current_item: Some(line.to_string()),
            });
        }

        None
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::test_fixture::NativeBundle;
    use std::path::Path;

    #[tokio::test]
    async fn test_process_runner_sets_minimal_env_and_no_path() {
        let fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/env"));
        let runner = ProcessRunner::new(Arc::new(fixture.open()));
        let literal = "ENTROPY_LITERAL=$(touch should-not-exist); 'quoted' *";
        let output = runner
            .run(
                ProcessSpec::new(EngineKind::Ffmpeg, [literal]),
                CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        let stdout = output.stdout_string_lossy();
        let variables: std::collections::HashMap<_, _> = stdout
            .lines()
            .map(|line| line.split_once('=').expect("env emits name=value"))
            .collect();
        assert!(!variables.contains_key("PATH"));
        assert!(!variables.contains_key("LD_PRELOAD"));
        assert!(!variables.contains_key("PYTHONPATH"));
        assert!(!variables.contains_key("DBUS_SESSION_BUS_ADDRESS"));
        assert_eq!(variables.get("LC_ALL"), Some(&"C.UTF-8"));
        assert_eq!(
            variables.get("ENTROPY_LITERAL"),
            Some(&literal.split_once('=').unwrap().1)
        );
        assert_eq!(variables.get("HOME"), variables.get("TMPDIR"));
        let temporary = variables.get("TMPDIR").unwrap();
        assert!(
            !Path::new(temporary).exists(),
            "private process directory must be removed"
        );
    }

    #[tokio::test]
    async fn test_process_runner_cancellation_terminates_child() {
        let fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/sleep"));
        let runner = ProcessRunner::new(Arc::new(fixture.open()));
        let token = CancellationToken::new();
        let token_clone = token.clone();
        let cancel = async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            token_clone.cancel();
        };
        let start = std::time::Instant::now();
        let (result, ()) = tokio::join!(
            runner.run(ProcessSpec::new(EngineKind::Ffmpeg, ["60"]), token, None),
            cancel,
        );
        assert!(matches!(result, Err(EngineError::ProcessCancelled)));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn process_runner_enforces_wall_deadline() {
        let fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/sleep"));
        let runner = ProcessRunner::new(Arc::new(fixture.open()));
        let spec =
            ProcessSpec::new(EngineKind::Ffmpeg, ["60"]).wall_timeout(Duration::from_millis(50));
        let start = std::time::Instant::now();
        let result = runner.run(spec, CancellationToken::new(), None).await;
        assert!(matches!(
            result,
            Err(EngineError::ProcessLimitExceeded {
                limit: "wall-clock"
            })
        ));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn oversized_pipes_are_drained_without_unbounded_capture_or_progress_lines() {
        use tokio::io::AsyncWriteExt;
        let (mut stdout, stdout_reader) = tokio::io::duplex(4096);
        let (mut stderr, stderr_reader) = tokio::io::duplex(4096);
        let (progress, mut updates) = tokio::sync::mpsc::channel(16);
        let write = async move {
            let chunk = [b'x'; 8192];
            for _ in 0..(MAX_PROCESS_OUTPUT_BYTES / chunk.len() + 8) {
                stdout.write_all(&chunk).await.unwrap();
                stderr.write_all(&chunk).await.unwrap();
            }
            stdout
                .write_all(b"\nframe=42\nprogress=end\n")
                .await
                .unwrap();
            stderr.write_all(b"\n").await.unwrap();
        };
        let read = async {
            tokio::join!(
                drain_process_output(stdout_reader, true, Some(progress)),
                drain_process_output(stderr_reader, false, None),
            )
        };
        let ((), (captured_out, captured_err)) =
            tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(write, read) })
                .await
                .expect("bounded pipes must keep draining after capture fills");
        assert_eq!(captured_out, vec![b'x'; MAX_PROCESS_OUTPUT_BYTES]);
        assert_eq!(captured_err, vec![b'x'; MAX_PROCESS_OUTPUT_BYTES]);
        let mut finished = false;
        while let Some(update) = updates.recv().await {
            finished |= update.fraction == 1.0;
        }
        assert!(
            finished,
            "valid progress after an oversized line must still be parsed"
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn network_filter_denies_ip_and_uring_but_allows_local_ipc_in_isolated_child() {
        // Fork isolates irreversible seccomp restrictions from the test harness.
        // The child uses only async-signal-safe libc calls after fork.
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            let mut exit_code = 0;
            if restrict_processing_network().is_err() {
                unsafe { libc::_exit(10) };
            }
            for domain in [libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK] {
                let fd = unsafe { libc::socket(domain, libc::SOCK_STREAM, 0) };
                if fd >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                    exit_code = 11;
                }
                if fd >= 0 {
                    unsafe { libc::close(fd) };
                }
                let mut pair = [-1; 2];
                let result =
                    unsafe { libc::socketpair(domain, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) };
                if result != -1
                    || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM)
                {
                    exit_code = 12;
                }
                if result == 0 {
                    unsafe {
                        libc::close(pair[0]);
                        libc::close(pair[1]);
                    }
                }
            }
            let mut pair = [-1; 2];
            if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, pair.as_mut_ptr()) }
                != 0
            {
                exit_code = 13;
            } else {
                unsafe {
                    libc::close(pair[0]);
                    libc::close(pair[1]);
                }
            }
            let result = unsafe {
                libc::syscall(
                    libc::SYS_io_uring_setup,
                    1u32,
                    std::ptr::null_mut::<libc::c_void>(),
                )
            };
            if result != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                exit_code = 14;
            }
            unsafe { libc::_exit(exit_code) };
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert!(
            libc::WIFEXITED(status),
            "isolated network child status: {status}"
        );
        assert_eq!(libc::WEXITSTATUS(status), 0);
        // The parent remains unrestricted and can still create local sockets.
        std::os::unix::net::UnixStream::pair().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_group_guard_kills_term_ignoring_descendants() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let reader = unsafe { OwnedFd::from_raw_fd(pipe[0]) };
        let writer = unsafe { OwnedFd::from_raw_fd(pipe[1]) };
        let leader = unsafe { libc::fork() };
        assert!(leader >= 0);
        if leader == 0 {
            unsafe {
                libc::close(reader.as_raw_fd());
                if libc::setsid() < 0 {
                    libc::_exit(20);
                }
                let descendant = libc::fork();
                if descendant < 0 {
                    libc::_exit(21);
                }
                if descendant == 0 {
                    libc::signal(libc::SIGTERM, libc::SIG_IGN);
                    let pid = libc::getpid();
                    libc::write(
                        writer.as_raw_fd(),
                        std::ptr::from_ref(&pid).cast(),
                        size_of::<i32>(),
                    );
                }
                libc::close(writer.as_raw_fd());
                loop {
                    libc::pause();
                }
            }
        }
        drop(writer);
        let guard = Containment::group(Some(leader));
        let mut ready = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(
            unsafe { libc::poll(&mut ready, 1, 2000) },
            1,
            "descendant must signal readiness"
        );
        let mut descendant = 0i32;
        assert_eq!(
            unsafe {
                libc::read(
                    reader.as_raw_fd(),
                    std::ptr::from_mut(&mut descendant).cast(),
                    size_of::<i32>(),
                )
            },
            size_of::<i32>() as isize,
        );
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, descendant, 0) };
        assert!(
            pidfd >= 0,
            "descendant must be alive before group cancellation"
        );
        let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd as i32) };
        drop(guard);
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(leader, &mut status, 0) }, leader);
        assert!(libc::WIFSIGNALED(status));
        let mut exited = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(
            unsafe { libc::poll(&mut exited, 1, 2000) },
            1,
            "SIGKILL must reach the TERM-ignoring descendant"
        );
    }

    #[test]
    fn test_ffmpeg_progress_parsing() {
        let mut tracker = FfmpegProgressTracker::new();
        tracker.set_total_frames(100);

        let p1 = tracker.feed_line("frame=25").unwrap();
        assert_eq!(p1.completed_items, 25);
        assert!((p1.fraction - 0.25).abs() < 1e-4);

        // Lower frame line shouldn't regress monotonic fraction
        let p2 = tracker.feed_line("frame=10").unwrap();
        assert_eq!(p2.completed_items, 25);
        assert!((p2.fraction - 0.25).abs() < 1e-4);

        let p3 = tracker.feed_line("progress=end").unwrap();
        assert_eq!(p3.fraction, 1.0);
    }
}
