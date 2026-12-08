//! `ImageBackend`: Production image processing backend for Entropy.
//!
//! Handles image operations: `Convert`, `Compress`, `Resize`, `Crop`, `Rotate`,
//! `RemoveMetadata`, and `Inspect` across standard formats:
//! PNG, JPEG, WebP, AVIF, TIFF, and BMP via `image`, `fast_image_resize`, and `oxipng`.
//!
//! # Safety and Invariants
//! - **Original Preservation**: Originals are never overwritten or modified in-place.
//! - **Atomic Staging**: Outputs stage in hidden siblings on the destination filesystem
//!   and are published atomically via `OutputTransaction` with no-clobber guarantees.
//! - **Staged Reopening & Validation**: All staged files are reopened, decoded with limits,
//!   and verified before publication commit.
//! - **Decoded-Pixel Defense**: Strict bounds on image dimensions (max 16,384px) and
//!   maximum pixel count / memory allocation prevent decompression bombs and allocation DoS.
//! - **Off-Thread Execution**: Blocking CPU-bound image work runs on `tokio::task::spawn_blocking`
//!   to avoid stalling the async scheduler.
//! - **Monotonic Progress & Cancellation**: Responsive cancellation between items, monotonic
//!   `JobProgress` reporting.
//! - **No Fake Outputs**: `Inspect` returns diagnostic result metadata without creating dummy files.

use entropy_core::jobs::JobError;
use tokio_util::sync::CancellationToken;

use crate::process::ProcessRunner;

mod batch;
mod decode;
mod encode;
mod format;
mod jpeg;
mod metadata;
mod paths;
mod pipeline;
mod png;
mod svg;
mod tiff;
mod transform;
mod validator;
mod webp;

#[cfg(test)]
mod test_support;

pub use batch::ImageBackend;
pub use decode::{
    MAX_ALLOC_BYTES, MAX_DECODED_PIXELS, MAX_ENCODED_IMAGE_BYTES, MAX_IMAGE_DIMENSION,
    load_image_with_limits,
};
pub use format::ImageTarget;
pub use metadata::read_image_metadata;

pub(crate) use decode::{checked_image_bytes, image_limits};
pub(crate) use jpeg::{JpegMetadata, decode_jpeg_with_metadata, encode_jpeg};
pub(crate) use png::optimize_png_with;

fn check_cancelled(cancellation: &CancellationToken) -> Result<(), JobError> {
    if cancellation.is_cancelled() {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

fn require_runner(runner: Option<&ProcessRunner>) -> Result<&ProcessRunner, JobError> {
    runner.ok_or_else(|| JobError::EngineFailed {
        message: "this codec requires the verified private engine bundle".into(),
    })
}
