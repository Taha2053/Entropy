// SPDX-License-Identifier: AGPL-3.0-or-later
//! Best-effort wheel feedback using bundled audio and native playback only.

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};

    const MAX_PLAYERS: usize = 4;
    const PLAYBACK_BUDGET: Duration = Duration::from_secs(5);
    const SOUND: &[u8] = include_bytes!("../../../data/sounds/wheel-switch.wav");

    #[derive(Default)]
    struct Playback {
        asset: Option<tempfile::NamedTempFile>,
        children: Vec<Child>,
    }

    #[derive(Default)]
    struct Player {
        stopping: AtomicBool,
        active: AtomicUsize,
        playback: Mutex<Playback>,
    }

    static PLAYER: LazyLock<Player> = LazyLock::new(Player::default);

    struct Slot(&'static AtomicUsize);

    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Release);
        }
    }

    fn prepare_asset(runtime: &Path) -> std::io::Result<tempfile::NamedTempFile> {
        let metadata = runtime.symlink_metadata()?;
        // Playback helpers open by path. Do not stage audio in a shared or
        // redirected runtime directory where another user could replace it.
        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let mut asset = tempfile::Builder::new()
            .prefix("entropy-wheel-sound-")
            .suffix(".wav")
            .tempfile_in(runtime)?;
        asset.write_all(SOUND)?;
        Ok(asset)
    }

    impl Player {
        fn start(&self) -> Option<u32> {
            static HELPER: LazyLock<Option<&'static str>> = LazyLock::new(|| {
                ["/usr/bin/pw-play", "/usr/bin/paplay", "/usr/bin/aplay"]
                    .into_iter()
                    .find(|helper| Path::new(helper).is_file())
            });
            let helper = (*HELPER)?;
            let mut playback = self.playback.lock().ok()?;
            if self.stopping.load(Ordering::Acquire) {
                return None;
            }
            if playback.asset.is_none() {
                playback.asset = Some(prepare_asset(&gtk::glib::user_runtime_dir()).ok()?);
            }
            let child = Command::new(helper)
                .arg(playback.asset.as_ref()?.path())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let pid = child.id();
            playback.children.push(child);
            Some(pid)
        }

        fn wait(&self, pid: u32) {
            let deadline = Instant::now() + PLAYBACK_BUDGET;
            loop {
                {
                    let Ok(mut playback) = self.playback.lock() else {
                        return;
                    };
                    let Some(index) = playback.children.iter().position(|child| child.id() == pid)
                    else {
                        return; // Shutdown already killed and reaped this child.
                    };
                    let child = &mut playback.children[index];
                    match child.try_wait() {
                        Ok(None) if Instant::now() < deadline => {}
                        status => {
                            let mut child = playback.children.swap_remove(index);
                            if !matches!(status, Ok(Some(_))) {
                                let _ = child.kill();
                            }
                            let _ = child.wait();
                            return;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        fn shutdown(&self) {
            self.stopping.store(true, Ordering::Release);
            if let Ok(mut playback) = self.playback.lock() {
                for child in &mut playback.children {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                playback.children.clear();
                playback.asset = None;
            }
        }
    }

    // `fetch_update` is deprecated in favour of `try_update` after Rust 1.97,
    // which the workspace pins; switch when the pin moves past it.
    #[allow(deprecated)]
    pub fn play() {
        let player = &*PLAYER;
        if player.stopping.load(Ordering::Acquire)
            || player
                .active
                .fetch_update(Ordering::Acquire, Ordering::Relaxed, |active| {
                    (active < MAX_PLAYERS).then_some(active + 1)
                })
                .is_err()
        {
            return;
        }
        let slot = Slot(&player.active);
        // No queued stale clicks: overlap is bounded, and no thread polls once
        // its own playback finishes. Dropping a failed spawn releases the slot.
        let _ = std::thread::Builder::new()
            .name("entropy-sound".into())
            .spawn(move || {
                let _slot = slot;
                if let Some(pid) = player.start() {
                    player.wait(pid);
                }
            });
    }

    pub fn shutdown() {
        PLAYER.shutdown();
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn audio_staging_rejects_shared_or_redirected_runtime_directories() {
            let root = tempfile::tempdir().unwrap();
            let private = root.path().join("private");
            std::fs::create_dir(&private).unwrap();
            std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
            let asset = prepare_asset(&private).unwrap();
            assert_eq!(std::fs::read(asset.path()).unwrap(), SOUND);
            assert_eq!(asset.path().metadata().unwrap().mode() & 0o777, 0o600);
            let redirected = root.path().join("redirected");
            std::os::unix::fs::symlink(&private, &redirected).unwrap();
            assert!(prepare_asset(&redirected).is_err());
            std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(prepare_asset(&private).is_err());
        }

        #[test]
        fn shutdown_reaps_only_its_owned_audio_process() {
            let player = Player::default();
            let owned = Command::new("/usr/bin/sleep").arg("2").spawn().unwrap();
            let owned_pid = owned.id();
            let mut unrelated = Command::new("/usr/bin/sleep").arg("2").spawn().unwrap();
            player.playback.lock().unwrap().children.push(owned);
            player.shutdown();
            let owned_exists = Path::new(&format!("/proc/{owned_pid}")).exists();
            let unrelated_running = unrelated.try_wait().unwrap().is_none();
            let _ = unrelated.kill();
            let _ = unrelated.wait();
            assert!(
                !owned_exists,
                "audio player survived shutdown or was not reaped"
            );
            assert!(unrelated_running, "shutdown affected an unrelated process");
        }
    }
}

#[cfg(windows)]
mod win32 {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    use windows::core::PCWSTR;

    #[repr(align(2))]
    struct Wave([u8; include_bytes!("../../../data/sounds/wheel-switch.wav").len()]);

    static WAVE: Wave = Wave(*include_bytes!("../../../data/sounds/wheel-switch.wav"));
    static STOPPING: AtomicBool = AtomicBool::new(false);

    pub fn play() {
        if !STOPPING.load(Ordering::Acquire) {
            // SND_MEMORY reads bytes, not text. Static storage remains live
            // until asynchronous playback finishes; no temporary path is used.
            let _ = unsafe {
                PlaySoundW(
                    PCWSTR(WAVE.0.as_ptr().cast()),
                    None,
                    SND_ASYNC | SND_MEMORY | SND_NODEFAULT,
                )
            };
        }
    }

    pub fn shutdown() {
        STOPPING.store(true, Ordering::Release);
        let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_ASYNC) };
    }
}

pub fn play_wheel_switch_sound() {
    #[cfg(target_os = "linux")]
    linux::play();
    #[cfg(windows)]
    win32::play();
}

pub fn shutdown() {
    #[cfg(target_os = "linux")]
    linux::shutdown();
    #[cfg(windows)]
    win32::shutdown();
}
