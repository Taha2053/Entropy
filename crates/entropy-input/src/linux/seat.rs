// SPDX-License-Identifier: AGPL-3.0-or-later

use std::time::Duration;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, connection::Builder};

const LOGIN: &str = "org.freedesktop.login1";
const SEAT0: &str = "/org/freedesktop/login1/seat/seat0";
const DBUS_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct Logind {
    bus: Option<Connection>,
}

impl Logind {
    pub(super) fn active_uid(&mut self) -> Option<libc::uid_t> {
        let result = zbus::block_on(async {
            if self.bus.is_none() {
                self.bus = Some(
                    Builder::system()
                        .method_timeout(DBUS_TIMEOUT)
                        .build()
                        .await?,
                );
            }
            let bus = self.bus.as_ref().expect("system bus connected");
            let (session, path) = <(String, OwnedObjectPath)>::try_from(
                property(bus, SEAT0, "org.freedesktop.login1.Seat", "ActiveSession").await?,
            )?;
            if session.is_empty() {
                return Ok::<_, zbus::Error>(None);
            }
            let (uid, _) = <(u32, OwnedObjectPath)>::try_from(
                property(bus, path.as_str(), "org.freedesktop.login1.Session", "User").await?,
            )?;
            // The seat may have switched while resolving the session's UID.
            let active = bool::try_from(
                property(
                    bus,
                    path.as_str(),
                    "org.freedesktop.login1.Session",
                    "Active",
                )
                .await?,
            )?;
            Ok(active.then_some(uid))
        });
        match result {
            Ok(uid) => uid,
            Err(_) => {
                self.bus = None;
                None
            }
        }
    }
}

async fn property(
    bus: &Connection,
    path: &str,
    interface: &str,
    name: &str,
) -> zbus::Result<OwnedVariant> {
    // Query logind directly: a proxy property cache can lag a seat switch.
    bus.call_method(
        Some(LOGIN),
        path,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(interface, name),
    )
    .await?
    .body()
    .deserialize()
}
