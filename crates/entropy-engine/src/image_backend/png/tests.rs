use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, JobId, JobRequest, JobStatus,
    OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use image::ImageFormat;
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::{create_test_image, make_test_context};

#[tokio::test]
async fn test_compress_lossless_png() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "compress.png", ImageFormat::Png, 16, 16);
    let out_dir = temp.path().join("out_compress");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Compress,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossless,
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    let out_file = &result.outputs[0];
    let original_img = image::open(&input).unwrap().to_rgba8();
    let compressed_img = image::open(out_file).unwrap().to_rgba8();

    assert_eq!(original_img.dimensions(), compressed_img.dimensions());
    assert_eq!(original_img.into_raw(), compressed_img.into_raw());
}
