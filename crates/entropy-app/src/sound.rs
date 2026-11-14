// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sound effect playback for radial wheel interactions.

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

static SOUND_FILE: OnceLock<Option<String>> = OnceLock::new();

/// Play the radial wheel toggle / wedge switch click sound asynchronously.
pub fn play_wheel_switch_sound() {
    std::thread::spawn(|| {
        let sound_path = SOUND_FILE.get_or_init(|| {
            // First preference: extract from the embedded GResource into the
            // per-user runtime directory. A fixed name in shared /tmp would let
            // another local user pre-plant a symlink or file at that path.
            if let Ok(bytes) = gtk::gio::resources_lookup_data(
                "/io/entropy/Entropy/sounds/wheel-switch.ogg",
                gtk::gio::ResourceLookupFlags::NONE,
            ) {
                let runtime_dir = gtk::glib::user_runtime_dir();
                let target = runtime_dir.join("entropy-wheel-switch.ogg");
                let written = tempfile::Builder::new()
                    .prefix(".entropy-wheel-switch")
                    .tempfile_in(&runtime_dir)
                    .and_then(|mut file| {
                        std::io::Write::write_all(&mut file, bytes.as_ref())?;
                        file.persist(&target).map_err(|error| error.error)
                    });
                if written.is_ok() {
                    return Some(target.to_string_lossy().into_owned());
                }
            }

            // Secondary search: check relative data directories or installed bundle paths
            for candidate in [
                "data/sounds/wheel-switch.ogg",
                "data/sounds/wheel-switch.mp3",
                "/usr/share/entropy/sounds/wheel-switch.ogg",
            ] {
                if Path::new(candidate).is_file() {
                    return Some(candidate.to_string());
                }
            }

            None
        });
        if let Some(path) = sound_path.as_deref() {
            // Use PipeWire pw-play (modern Linux standard) or PulseAudio paplay or ALSA aplay
            for player in ["/usr/bin/pw-play", "/usr/bin/paplay", "/usr/bin/aplay"] {
                if Path::new(player).exists()
                    && let Ok(mut child) = Command::new(player)
                        .arg(path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                {
                    let _ = child.wait();
                    break;
                }
            }
        }
    });
}
