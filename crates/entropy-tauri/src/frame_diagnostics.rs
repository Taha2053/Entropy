// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opt-in numeric rAF instrumentation; excluded from normal builds and permissions.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{Listener, Manager};

const OUTPUT_ENV: &str = "ENTROPY_FRAME_TRACE";
const EVENT: &str = "entropy-frame-sample";
const MAX_SAMPLES: u8 = 12;
pub const SCRIPT: &str = include_str!("frame_diagnostics.js");

pub fn enabled() -> bool {
    std::env::var_os(OUTPUT_ENV).is_some()
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Counters {
    requested: u64,
    fired: u64,
    cancelled: u64,
    pending: u64,
    visible: bool,
}

#[derive(Serialize)]
struct Sample {
    index: u8,
    since_visible_ms: u64,
    #[serde(flatten)]
    counters: Counters,
}

struct Sink {
    file: Option<File>,
    visible_since: Option<Instant>,
    samples: u8,
}

fn open_output(path: PathBuf) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame trace path must be absolute",
        ));
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

pub fn install(app: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let Some(output) = std::env::var_os(OUTPUT_ENV) else {
        return Ok(());
    };
    let file = open_output(PathBuf::from(output))?;
    // Local wheel only, only in this explicit diagnostic build/session. Default
    // capabilities and all release builds retain their listen-only event scope.
    app.add_capability(
        tauri::ipc::CapabilityBuilder::new("entropy-frame-diagnostics")
            .window("wheel")
            .permission("core:event:allow-emit"),
    )?;
    let state = Mutex::new(Sink {
        file: Some(file),
        visible_since: None,
        samples: 0,
    });
    let handle = app.clone();
    app.listen(EVENT, move |event| {
        if event.payload().len() > 256 {
            return;
        }
        let Ok(counters) = serde_json::from_str::<Counters>(event.payload()) else {
            return;
        };
        let Some(window) = handle.get_webview_window("wheel") else {
            return;
        };
        let mut state = state.lock().expect("frame diagnostic sink lock");
        if !counters.visible || !window.is_visible().unwrap_or(false) {
            state.visible_since = None;
            return;
        }
        let elapsed = state
            .visible_since
            .get_or_insert_with(Instant::now)
            .elapsed();
        if elapsed < Duration::from_millis(750) || state.samples >= MAX_SAMPLES {
            return;
        }
        let sample = Sample {
            index: state.samples,
            since_visible_ms: elapsed.as_millis() as u64,
            counters,
        };
        let Some(file) = state.file.as_mut() else {
            return;
        };
        let result = serde_json::to_writer(&mut *file, &sample)
            .map_err(io::Error::other)
            .and_then(|()| file.write_all(b"\n"));
        let stop = match result {
            Ok(()) => {
                state.samples += 1;
                state.samples == MAX_SAMPLES
            }
            Err(error) => {
                eprintln!("entropy: frame diagnostic write failed: {error}");
                true
            }
        };
        if stop {
            state.file.take();
        }
        drop(state);
        if stop {
            handle.unlisten(event.id());
            let _ = window.eval("window.__entropyStopFrameProbe?.()");
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_trace_is_never_overwritten() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("trace.jsonl");
        std::fs::write(&path, b"existing private data").unwrap();
        assert_eq!(
            open_output(path.clone()).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(path).unwrap(), b"existing private data");
    }
}
