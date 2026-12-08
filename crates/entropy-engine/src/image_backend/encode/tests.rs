use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::JobError;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, ConvertOptions, JobId, JobRequest, JobStatus, OperationOptions,
    OutputLocation, OutputNaming, OutputSpec,
};
use image::{ImageFormat, ImageReader};
use std::sync::Arc;
use tempfile::tempdir;

use crate::bundle::EngineBundle;
use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::{create_test_image, make_test_context};

#[tokio::test]
async fn test_convert_format_png_to_jpeg_and_dimensions() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "test.png", ImageFormat::Png, 16, 16);
    let out_dir = temp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let initial_hash = blake3::hash(&fs::read(&input).unwrap());

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Jpeg,
            quality: Some(85),
        }),
    };

    assert!(backend.supports(&req));
    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    assert_eq!(result.outputs.len(), 1);
    let out_file = &result.outputs[0];
    assert_eq!(out_file, &out_dir.join("test.jpg"));
    assert!(out_file.exists());

    // Validate decoded image dimensions and format
    let decoded = ImageReader::open(out_file)
        .unwrap()
        .with_guessed_format()
        .unwrap();
    assert_eq!(decoded.format(), Some(ImageFormat::Jpeg));
    let (w, h) = decoded.into_dimensions().unwrap();
    assert_eq!((w, h), (16, 16));

    // Invariant: original is untouched
    let post_hash = blake3::hash(&fs::read(&input).unwrap());
    assert_eq!(initial_hash, post_hash);
}

#[tokio::test]
async fn test_convert_all_supported_formats() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "source.png", ImageFormat::Png, 12, 12);
    let backend = ImageBackend::new();

    let formats = [
        (ConvertFormat::Png, ImageFormat::Png, "png"),
        (ConvertFormat::Jpeg, ImageFormat::Jpeg, "jpg"),
        (ConvertFormat::WebP, ImageFormat::WebP, "webp"),
        (ConvertFormat::Tiff, ImageFormat::Tiff, "tiff"),
        (ConvertFormat::Bmp, ImageFormat::Bmp, "bmp"),
    ];

    for (target_fmt, expected_image_fmt, expected_ext) in formats {
        let out_dir = temp.path().join(format!("out_{expected_ext}"));
        fs::create_dir_all(&out_dir).unwrap();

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
                format: target_fmt,
                quality: Some(80),
            }),
        };

        assert!(backend.supports(&req));
        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(
            result.status,
            JobStatus::Completed,
            "failed converting to {:?}: {:?}",
            target_fmt,
            result.errors
        );
        assert_eq!(result.outputs.len(), 1);
        let out_file = &result.outputs[0];
        assert!(out_file.exists());

        let reader = ImageReader::open(out_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        assert_eq!(reader.format(), Some(expected_image_fmt));
        let (w, h) = reader.into_dimensions().unwrap();
        assert_eq!((w, h), (12, 12));
    }
}

#[tokio::test]
async fn test_convert_to_avif_without_bundle_fails_with_engine_error() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "source.png", ImageFormat::Png, 12, 12);
    let out_dir = temp.path().join("out_avif");
    fs::create_dir_all(&out_dir).unwrap();
    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Avif,
            quality: Some(80),
        }),
    };
    assert!(backend.supports(&req));
    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;
    assert_eq!(result.status, JobStatus::Failed);
    assert!(result.outputs.is_empty());
    assert!(
        result
            .errors
            .iter()
            .any(|e| matches!(e, JobError::EngineFailed { .. })),
        "expected EngineFailed, got {:?}",
        result.errors
    );
}

#[tokio::test]
#[ignore = "requires ENTROPY_IMAGE_TEST_BUNDLE pointing to a verified private bundle with heif-enc/heif-dec"]
async fn test_convert_png_to_heic_and_heic_to_png() {
    let root = std::env::var_os("ENTROPY_IMAGE_TEST_BUNDLE")
        .expect("set ENTROPY_IMAGE_TEST_BUNDLE to the absolute verified bundle root");
    let bundle = EngineBundle::open(root).expect("open verified engine bundle");
    assert!(
        crate::heif::is_heif_supported(&bundle),
        "bundle must provide verified heif-enc and heif-dec"
    );
    let backend = ImageBackend::with_bundle(Arc::new(bundle));
    let temp = tempdir().unwrap();
    let input_png = create_test_image(temp.path(), "source.png", ImageFormat::Png, 16, 16);
    let out_dir = temp.path().join("out_heic");
    fs::create_dir_all(&out_dir).unwrap();

    // 1. PNG -> HEIC
    let req_heic = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input_png.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir.clone()),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Heic,
            quality: Some(85),
        }),
    };

    assert!(backend.supports(&req_heic));
    let (ctx1, _rx1) = make_test_context();
    let res1 = backend.execute(req_heic, ctx1).await;
    assert_eq!(res1.status, JobStatus::Completed);
    assert_eq!(res1.outputs.len(), 1);
    let heic_file = &res1.outputs[0];
    assert!(heic_file.exists());
    assert!(heic_file.to_string_lossy().ends_with(".heic"));

    // Check magic bytes
    let bytes = fs::read(heic_file).unwrap();
    assert!(bytes.len() >= 12);
    assert_eq!(&bytes[4..8], b"ftyp");

    // 2. HEIC -> PNG
    let out_png_dir = temp.path().join("out_png_from_heic");
    fs::create_dir_all(&out_png_dir).unwrap();

    let req_png = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![heic_file.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_png_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Png,
            quality: None,
        }),
    };

    assert!(backend.supports(&req_png));
    let (ctx2, _rx2) = make_test_context();
    let res2 = backend.execute(req_png, ctx2).await;
    assert_eq!(res2.status, JobStatus::Completed);
    assert_eq!(res2.outputs.len(), 1);
    let png_file = &res2.outputs[0];
    assert!(png_file.exists());

    let reader = ImageReader::open(png_file)
        .unwrap()
        .with_guessed_format()
        .unwrap();
    assert_eq!(reader.format(), Some(ImageFormat::Png));
    let (w, h) = reader.into_dimensions().unwrap();
    assert_eq!((w, h), (16, 16));

    // 3. PNG -> AVIF via bundled heif-enc
    let out_avif_dir = temp.path().join("out_avif");
    fs::create_dir_all(&out_avif_dir).unwrap();
    let req_avif = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input_png.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_avif_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Avif,
            quality: Some(80),
        }),
    };
    assert!(backend.supports(&req_avif));
    let (ctx3, _rx3) = make_test_context();
    let res3 = backend.execute(req_avif, ctx3).await;
    assert_eq!(res3.status, JobStatus::Completed, "{:?}", res3.errors);
    assert_eq!(res3.outputs.len(), 1);
    let avif_file = &res3.outputs[0];
    assert!(avif_file.to_string_lossy().ends_with(".avif"));
    let bytes = fs::read(avif_file).unwrap();
    assert!(bytes.len() >= 12);
    assert_eq!(&bytes[4..8], b"ftyp");
    assert_eq!(&bytes[8..12], b"avif");
}
