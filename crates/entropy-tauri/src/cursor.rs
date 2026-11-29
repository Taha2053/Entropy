// SPDX-License-Identifier: AGPL-3.0-or-later
//! Physical cursor position for the in-app wheel launcher.

/// Return the pointer position in physical screen coordinates.
#[cfg(unix)]
pub fn position() -> Result<(i32, i32), String> {
    use entropy_desktop::desktop_trigger::x11::X11Client;
    let client = X11Client::connect().map_err(|error| error.to_string())?;
    let snapshot = client.poll_snapshot().map_err(|error| error.to_string())?;
    Ok((i32::from(snapshot.root_x), i32::from(snapshot.root_y)))
}

/// Return the pointer position in physical screen coordinates.
#[cfg(windows)]
pub fn position() -> Result<(i32, i32), String> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.map_err(|error| error.to_string())?;
    Ok((point.x, point.y))
}
