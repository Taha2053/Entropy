use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, JobError, JobId, JobRequest, JobStatus, OperationOptions, RotateAngle,
    RotateOptions,
};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::scheduler::{Backend, JobContext};

use super::PdfBackend;
use super::test_support::{create_test_pdf, make_output_spec};

#[tokio::test]
async fn test_cancellation_stops_processing() {
    let temp = tempdir().unwrap();
    let pdf1 = temp.path().join("doc1.pdf");
    let pdf2 = temp.path().join("doc2.pdf");

    fs::write(&pdf1, create_test_pdf(&["P1"])).unwrap();
    fs::write(&pdf2, create_test_pdf(&["P2"])).unwrap();

    let backend = PdfBackend::default();
    let (tx, _rx) = mpsc::channel(64);
    let token = CancellationToken::new();
    token.cancel(); // Pre-cancel

    let ctx = JobContext::new(token, tx);
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![pdf1, pdf2],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Cw90,
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Cancelled);
    assert_eq!(res.errors, vec![JobError::Cancelled]);
}
