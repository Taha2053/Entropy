use std::path::Path;

use entropy_core::jobs::{CollisionPolicy, JobProgress, OutputLocation, OutputNaming, OutputSpec};
use tokio_util::sync::CancellationToken;

use crate::scheduler::JobContext;

mod create;
mod extract;
mod inspect;
mod namespace;

fn test_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    (JobContext::new(CancellationToken::new(), tx), rx)
}

fn sample_spec(dest_dir: &Path) -> OutputSpec {
    OutputSpec {
        location: OutputLocation::Directory(dest_dir.to_path_buf()),
        collision: CollisionPolicy::Fail,
        naming: OutputNaming::default(),
    }
}
