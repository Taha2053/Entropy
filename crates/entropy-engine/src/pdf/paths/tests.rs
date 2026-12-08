use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, JobError, JobId, JobRequest, JobStatus, OperationOptions, OutputLocation,
    OutputNaming, OutputSpec, RotateAngle, RotateOptions,
};
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::PdfBackend;
use super::super::test_support::{create_test_pdf, make_context};

#[tokio::test]
async fn test_collision_policies_no_clobber() {
    let temp = tempdir().unwrap();
    let src_pdf = temp.path().join("source.pdf");
    fs::write(&src_pdf, create_test_pdf(&["PAGE_A"])).unwrap();

    let existing_dest = temp.path().join("source.pdf"); // Same name

    let backend = PdfBackend::default();

    // 1. CollisionPolicy::Fail when dest exists
    let (ctx, _rx) = make_context();
    let req_fail = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![src_pdf.clone()],
        output: OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Cw90,
        }),
    };
    let res_fail = backend.execute(req_fail, ctx).await;
    assert_eq!(res_fail.status, JobStatus::Failed);
    assert!(matches!(
        res_fail.errors[0],
        JobError::OutputCollision { .. }
    ));

    // 2. CollisionPolicy::AutoRename writes to "source (1).pdf" without overwriting
    let (ctx, _rx) = make_context();
    let req_rename = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![src_pdf.clone()],
        output: OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Cw90,
        }),
    };
    let res_rename = backend.execute(req_rename, ctx).await;
    assert_eq!(res_rename.status, JobStatus::Completed);
    assert_eq!(res_rename.outputs.len(), 1);

    let out_path = &res_rename.outputs[0];
    assert_ne!(out_path, &src_pdf);
    assert!(out_path.to_string_lossy().contains("(1)"));
    assert!(out_path.exists());
    assert!(existing_dest.exists());
}
