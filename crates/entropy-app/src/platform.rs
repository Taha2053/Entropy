// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop-facing integration isolated from the processing core.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(unix)]
use adw::prelude::*;
use entropy_core::jobs::JobResult;
use entropy_desktop::notification::{NotificationMessage, notification_for_result};
#[cfg(unix)]
use gtk::gio;

/// Native notification bridge. The core never imports desktop APIs.
#[derive(Clone)]
pub struct NotificationController {
    application: adw::Application,
    enabled: Rc<Cell<bool>>,
}

impl NotificationController {
    pub fn new(application: &adw::Application, enabled: bool) -> Self {
        Self {
            application: application.clone(),
            enabled: Rc::new(Cell::new(enabled)),
        }
    }
    pub fn application(&self) -> &adw::Application {
        &self.application
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.set(enabled);
    }

    pub fn notify_result(&self, result: &JobResult) {
        if !self.enabled.get() {
            return;
        }
        let Some(NotificationMessage { title, body }) = notification_for_result(result) else {
            return;
        };
        #[cfg(windows)]
        crate::tray::notify(title, &body);
        #[cfg(unix)]
        {
            let notification = gio::Notification::new(title);
            notification.set_body(Some(&body));
            notification.set_priority(gio::NotificationPriority::Normal);
            self.application
                .send_notification(Some(&format!("job-{}", result.id)), &notification);
        }
    }

    /// Report a failed wheel action. The daemon has no window of its own, so
    /// without this a file action error (e.g. a Bluetooth sender that could
    /// not start) would be invisible. Shown even with job notifications off.
    pub fn notify_error(&self, message: &str) {
        eprintln!("entropy: {message}");
        #[cfg(windows)]
        crate::tray::notify("Entropy action failed", message);
        #[cfg(unix)]
        {
            let notification = gio::Notification::new("Entropy action failed");
            notification.set_body(Some(message));
            notification.set_priority(gio::NotificationPriority::High);
            self.application
                .send_notification(Some("action-error"), &notification);
        }
    }
}
