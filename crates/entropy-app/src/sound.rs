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
            // First preference: extract from embedded GResource to tempdir
            if let Ok(bytes) = gtk::gio::resources_lookup_data(
                "/io/entropy/Entropy/sounds/wheel-switch.ogg",
                gtk::gio::ResourceLookupFlags::NONE,
            ) {
                let tmp_path = std::env::temp_dir().join("entropy-wheel-switch.ogg");
                if std::fs::write(&tmp_path, bytes.as_ref()).is_ok() {
                    return Some(tmp_path.to_string_lossy().into_owned());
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
