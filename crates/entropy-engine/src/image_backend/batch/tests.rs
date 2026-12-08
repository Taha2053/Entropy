use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, ConvertOptions, JobError, JobId, JobRequest, JobStatus,
    OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use image::ImageFormat;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::scheduler::Backend;
use crate::scheduler::JobContext;

use super::super::test_support::{create_test_image, make_test_context};
use super::ImageBackend;

#[tokio::test]
async fn test_collision_auto_rename() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "photo.png", ImageFormat::Png, 10, 10);
    let out_dir = temp.path().join("out_col");
    fs::create_dir_all(&out_dir).unwrap();

    // Pre-create existing output file
    let existing = out_dir.join("photo.png");
    fs::write(&existing, b"pre-existing content").unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Png,
            quality: None,
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    assert_eq!(result.outputs.len(), 1);
    let published = &result.outputs[0];
    let expected = out_dir.join("photo (1).png");
    assert_eq!(published, &expected);
    assert!(published.exists());

    // Existing file and source file remain intact
    assert_eq!(fs::read(&existing).unwrap(), b"pre-existing content");
}

#[tokio::test]
async fn test_collision_fail() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "photo.png", ImageFormat::Png, 10, 10);
    let out_dir = temp.path().join("out_col_fail");
    fs::create_dir_all(&out_dir).unwrap();

    let existing = out_dir.join("photo.png");
    fs::write(&existing, b"pre-existing content").unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Png,
            quality: None,
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Failed);
    assert!(result.outputs.is_empty());
    assert!(matches!(result.errors[0], JobError::OutputCollision { .. }));
    assert_eq!(fs::read(&existing).unwrap(), b"pre-existing content");
}

#[tokio::test]
async fn test_collision_skip() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "photo.png", ImageFormat::Png, 10, 10);
    let out_dir = temp.path().join("out_col_skip");
    fs::create_dir_all(&out_dir).unwrap();

    let existing = out_dir.join("photo.png");
    fs::write(&existing, b"pre-existing content").unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Skip,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Png,
            quality: None,
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    assert!(result.outputs.is_empty());
    assert_eq!(result.errors.len(), 1);
    assert!(matches!(result.errors[0], JobError::OutputCollision { .. }));
    assert_eq!(fs::read(&existing).unwrap(), b"pre-existing content");
}

#[tokio::test]
async fn test_batch_reports_outputs_in_input_order_and_monotonic_progress() {
    let temp = tempdir().unwrap();
    let out_dir = temp.path().join("out");
    fs::create_dir(&out_dir).unwrap();
    let inputs = vec![
        create_test_image(temp.path(), "z.png", ImageFormat::Png, 512, 512),
        create_test_image(temp.path(), "a.png", ImageFormat::Png, 12, 12),
        create_test_image(temp.path(), "m.png", ImageFormat::Png, 32, 24),
    ];
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs,
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming {
                use_new_extension: true,
                ..OutputNaming::default()
            },
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Jpeg,
            quality: None,
        }),
    };
    let (ctx, mut progress) = make_test_context();
    let result = ImageBackend::new().execute(req, ctx).await;
    assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
    assert_eq!(
        result.outputs,
        ["z.jpg", "a.jpg", "m.jpg"].map(|name| out_dir.join(name))
    );
    let counts = std::iter::from_fn(|| progress.try_recv().ok())
        .map(|update| update.completed_items)
        .collect::<Vec<_>>();
    assert_eq!(counts, [0, 1, 2, 3]);
}

#[tokio::test]
async fn test_cancellation() {
    let temp = tempdir().unwrap();
    let mut inputs = Vec::new();
    for i in 0..5 {
        inputs.push(create_test_image(
            temp.path(),
            &format!("batch_{i}.png"),
            ImageFormat::Png,
            10,
            10,
        ));
    }

    let out_dir = temp.path().join("out_cancel");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs,
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Jpeg,
            quality: None,
        }),
    };

    let token = CancellationToken::new();
    token.cancel(); // Cancel immediately

    let (tx, _rx) = tokio::sync::mpsc::channel(64);
    let ctx = JobContext::new(token, tx);
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Cancelled);
    assert!(
        result
            .errors
            .iter()
            .any(|e| matches!(e, JobError::Cancelled))
    );
}
