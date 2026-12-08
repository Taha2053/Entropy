use std::path::Path;

use entropy_core::jobs::JobError;
use tokio_util::sync::CancellationToken;

use crate::EngineError;
use crate::output::OutputValidator;
use crate::process::ProcessRunner;

use super::check_cancelled;
use super::decode::{checked_image_bytes, load_image_with_limits};
use super::format::{ImageTarget, detect_input_target};

pub(super) struct ImageValidator<'a> {
    pub(super) expected_target: ImageTarget,
    pub(super) runner: Option<&'a ProcessRunner>,
    pub(super) cancellation: &'a CancellationToken,
}

impl OutputValidator for ImageValidator<'_> {
    fn validate(&self, staged_path: &Path) -> Result<(), EngineError> {
        let validate = || -> Result<(), JobError> {
            check_cancelled(self.cancellation)?;
            if detect_input_target(staged_path)? != self.expected_target {
                return Err(JobError::ValidationFailed {
                    message: "staged raster format mismatch".into(),
                });
            }
            let img = load_image_with_limits(staged_path, self.runner, self.cancellation)?;
            checked_image_bytes(
                img.width(),
                img.height(),
                u64::from(img.color().bytes_per_pixel()).max(4),
            )?;
            check_cancelled(self.cancellation)
        };
        validate().map_err(|error| match error {
            JobError::Cancelled => EngineError::ProcessCancelled,
            error => EngineError::ValidationFailed {
                message: format!("{error:?}"),
            },
        })
    }
}
