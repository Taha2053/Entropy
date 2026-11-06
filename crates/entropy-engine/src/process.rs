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
#[cfg(unix)]
const MAX_OUTPUT_FILE_BYTES: libc::rlim_t = 64 * 1024 * 1024 * 1024;

/// Specification for executing an engine process.
#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub engine: EngineKind,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub wall_timeout: Duration,
}

impl ProcessSpec {
    /// Create a new process specification for `engine` with argument list.
    pub fn new(engine: EngineKind, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        Self {
            engine,
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            wall_timeout: DEFAULT_WALL_TIMEOUT,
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
        let temp_dir = tempfile::TempDir::new().map_err(EngineError::Io)?;

        // 3. Configure command with direct argument vector (no shell)
        let mut cmd = tokio::process::Command::new(exe_path);
        cmd.args(&spec.args);

        // 4. Clear environment and inject only safe minimal variables
        cmd.env_clear();
        cmd.env("LC_ALL", "C.UTF-8");
        cmd.env("LANG", "C.UTF-8");
        cmd.env("TZ", "UTC");

        // Companion libraries path
        let lib_dir = self.bundle.install_root().join("lib");
        let eng_libs_dir = lib_dir.join("engine-libraries");
        let ld_path = format!("{}:{}", lib_dir.display(), eng_libs_dir.display());
        cmd.env("LD_LIBRARY_PATH", ld_path);
        cmd.env("TMPDIR", temp_dir.path());
        if spec.engine == EngineKind::Ghostscript {
            let ghostscript_share = self.bundle.install_root().join("share/ghostscript");
            let gs_lib = format!(
                "{}:{}",
                ghostscript_share.join("Resource").display(),
                ghostscript_share.join("iccprofiles").display()
            );
            cmd.env("GS_LIB", gs_lib);
        }

        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }

        // 5. Isolate the process group and apply hard resource ceilings.
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for (resource, limit) in [
                    (libc::RLIMIT_AS, MAX_ADDRESS_SPACE_BYTES),
                    (libc::RLIMIT_FSIZE, MAX_OUTPUT_FILE_BYTES),
                    (libc::RLIMIT_NOFILE, 512),
                    (libc::RLIMIT_CPU, DEFAULT_WALL_TIMEOUT.as_secs()),
                ] {
                    let limits = libc::rlimit {
                        rlim_cur: limit,
                        rlim_max: limit,
                    };
                    if libc::setrlimit(resource, &limits) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }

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

        let pid = child.id().map(|p| p as i32);

        let stdout_pipe = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");

        // 7. Concurrent bounded stream reading and progress parsing
        let is_ffmpeg = spec.engine == EngineKind::Ffmpeg;
        let progress_for_reader = progress.clone();

        let stdout_task = tokio::spawn(drain_process_output(
            stdout_pipe,
            is_ffmpeg,
            progress_for_reader,
        ));
        let stderr_task = tokio::spawn(drain_process_output(stderr_pipe, is_ffmpeg, progress));

        // 8. Wait for completion, cancellation, or the wall-clock deadline.
        tokio::select! {
            _ = cancellation.cancelled() => {
                terminate_process(&mut child, pid).await;
                stdout_task.abort();
                stderr_task.abort();
                Err(EngineError::ProcessCancelled)
            }
            _ = tokio::time::sleep(spec.wall_timeout) => {
                terminate_process(&mut child, pid).await;
                stdout_task.abort();
                stderr_task.abort();
                Err(EngineError::ProcessLimitExceeded { limit: "wall-clock" })
            }
            status_res = child.wait() => {
                let status = status_res.map_err(EngineError::Io)?;
                let stdout = stdout_task.await.unwrap_or_default();
                let stderr = stderr_task.await.unwrap_or_default();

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
            }
        }
    }
}

async fn terminate_process(child: &mut tokio::process::Child, pid: Option<i32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let process_group = -pid;
        unsafe {
            libc::kill(process_group, libc::SIGTERM);
        }
        let grace = tokio::time::sleep(Duration::from_millis(300));
        tokio::pin!(grace);
        tokio::select! {
            _ = child.wait() => return,
            _ = &mut grace => {}
        }
        unsafe {
            libc::kill(process_group, libc::SIGKILL);
        }
        let _ = child.wait().await;
        return;
    }

    let _ = child.kill().await;
    let _ = child.wait().await;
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
    use crate::bundle::Sha256;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use tempfile::tempdir;

    fn make_test_executable(path: &Path, script: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, script).unwrap();
        #[cfg(unix)]
        {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn setup_dummy_bundle(root: &Path, engine_kind: &str, script: &str) -> Arc<EngineBundle> {
        let bin_rel = format!("engines/{engine_kind}");
        let bin_path = root.join(&bin_rel);
        make_test_executable(&bin_path, script);
        let sha = Sha256::digest_hex(script.as_bytes());

        let manifest_dir = root.join("share/entropy");
        fs::create_dir_all(&manifest_dir).unwrap();

        let manifest_json = format!(
            r#"{{
                "schema_version": 1,
                "engines": {{
                    "{engine_kind}": {{
                        "path": "{bin_rel}",
                        "version": "1.0",
                        "sha256": "{sha}",
                        "executable": true
                    }}
                }}
            }}"#
        );
        fs::write(manifest_dir.join("engine-manifest.json"), manifest_json).unwrap();
        Arc::new(EngineBundle::open(root).unwrap())
    }

    #[tokio::test]
    async fn test_process_runner_sets_minimal_env_and_no_path() {
        let temp = tempdir().unwrap();
        // Script that prints PATH and LC_ALL to stdout
        let script = "#!/bin/sh\necho PATH=$PATH\necho LC_ALL=$LC_ALL\n";
        let bundle = setup_dummy_bundle(temp.path(), "ffmpeg", script);

        let runner = ProcessRunner::new(bundle);
        let spec = ProcessSpec::new(EngineKind::Ffmpeg, Vec::<String>::new());
        let token = CancellationToken::new();

        let output = runner.run(spec, token, None).await.unwrap();
        let stdout = output.stdout_string_lossy();

        // PATH must be empty because env_clear was called and PATH was never injected
        assert!(stdout.contains("PATH="));
        assert!(!stdout.contains("PATH=/usr/bin"));
        assert!(stdout.contains("LC_ALL=C.UTF-8"));
    }

    #[tokio::test]
    async fn test_process_runner_cancellation_terminates_group() {
        let temp = tempdir().unwrap();
        // Script that sleeps for a long time
        let script = "#!/bin/sh\nsleep 60\n";
        let bundle = setup_dummy_bundle(temp.path(), "ffmpeg", script);

        let runner = ProcessRunner::new(bundle);
        let spec = ProcessSpec::new(EngineKind::Ffmpeg, Vec::<String>::new());
        let token = CancellationToken::new();

        let token_clone = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            token_clone.cancel();
        });

        let start = std::time::Instant::now();
        let result = runner.run(spec, token, None).await;
        let elapsed = start.elapsed();

        assert!(matches!(result, Err(EngineError::ProcessCancelled)));
        assert!(elapsed < std::time::Duration::from_secs(2));
    }

    #[tokio::test]
    async fn process_runner_enforces_wall_deadline() {
        let temp = tempdir().unwrap();
        let script = "#!/bin/sh\nwhile :; do :; done\n";
        let bundle = setup_dummy_bundle(temp.path(), "ffmpeg", script);
        let runner = ProcessRunner::new(bundle);
        let spec = ProcessSpec::new(EngineKind::Ffmpeg, Vec::<String>::new())
            .wall_timeout(Duration::from_millis(50));
        let result = runner.run(spec, CancellationToken::new(), None).await;
        assert!(matches!(
            result,
            Err(EngineError::ProcessLimitExceeded {
                limit: "wall-clock"
            })
        ));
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
