use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, ConvertFormat, ConvertOptions, CropOptions,
    JobId, JobRequest, OperationOptions, OutputLocation, OutputNaming, OutputSpec, ResizeOptions,
    RotateAngle, RotateOptions,
};
use image::ImageFormat;
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::{create_test_image, make_test_context};
use super::heif_recompression_quality;

#[test]
fn test_heif_compression_presets_use_codec_quality_scale() {
    assert_eq!([90, 80, 65].map(heif_recompression_quality), [60, 53, 43]);
    assert_eq!(heif_recompression_quality(1), 1);
}

#[tokio::test]
async fn test_originals_unchanged() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "pristine.png", ImageFormat::Png, 16, 16);
    let original_bytes = fs::read(&input).unwrap();
    let initial_hash = blake3::hash(&original_bytes);

    let out_dir = temp.path().join("out_pristine");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();

    // 1. Convert
    let req_convert = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Jpeg,
            quality: None,
        }),
    };
    let (ctx, _rx) = make_test_context();
    let _ = backend.execute(req_convert, ctx).await;
    assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

    // 2. Resize
    let req_resize = JobRequest {
        id: JobId::new(),
        operation: OperationId::Resize,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Resize(ResizeOptions {
            width: Some(8),
            height: Some(8),
            maintain_aspect: false,
        }),
    };
    let (ctx, _rx) = make_test_context();
    let _ = backend.execute(req_resize, ctx).await;
    assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

    // 3. Crop
    let req_crop = JobRequest {
        id: JobId::new(),
        operation: OperationId::Crop,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Crop(CropOptions {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        }),
    };
    let (ctx, _rx) = make_test_context();
    let _ = backend.execute(req_crop, ctx).await;
    assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

    // 4. Rotate
    let req_rot = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Cw90,
        }),
    };
    let (ctx, _rx) = make_test_context();
    let _ = backend.execute(req_rot, ctx).await;
    assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

    // 5. Compress
    let req_comp = JobRequest {
        id: JobId::new(),
        operation: OperationId::Compress,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossless,
        }),
    };
    let (ctx, _rx) = make_test_context();
    let _ = backend.execute(req_comp, ctx).await;
    assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));

    // 6. RemoveMetadata
    let req_meta = JobRequest {
        id: JobId::new(),
        operation: OperationId::RemoveMetadata,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::RemoveMetadata,
    };
    let (ctx, _rx) = make_test_context();
    let _ = backend.execute(req_meta, ctx).await;
    assert_eq!(initial_hash, blake3::hash(&fs::read(&input).unwrap()));
}
