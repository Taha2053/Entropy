use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CropOptions, JobId, JobRequest, JobStatus, OperationOptions, OutputLocation,
    OutputNaming, OutputSpec, ResizeOptions, RotateAngle, RotateOptions,
};
use image::{DynamicImage, ImageFormat, ImageReader, RgbaImage};
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::{create_test_image, make_test_context};

#[tokio::test]
async fn test_resize_preserving_aspect() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "aspect.png", ImageFormat::Png, 20, 10);
    let out_dir = temp.path().join("out_resize");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Resize,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Resize(ResizeOptions {
            width: Some(10),
            height: None,
            maintain_aspect: true,
        }),
    };

    assert!(backend.supports(&req));
    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    let out_file = &result.outputs[0];

    let reader = ImageReader::open(out_file)
        .unwrap()
        .with_guessed_format()
        .unwrap();
    let (w, h) = reader.into_dimensions().unwrap();
    assert_eq!((w, h), (10, 5));
}

#[tokio::test]
async fn test_resize_explicit_dimensions_no_aspect() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "no_aspect.png", ImageFormat::Png, 20, 10);
    let out_dir = temp.path().join("out_no_aspect");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Resize,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Resize(ResizeOptions {
            width: Some(30),
            height: Some(15),
            maintain_aspect: false,
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    let out_file = &result.outputs[0];
    let reader = ImageReader::open(out_file)
        .unwrap()
        .with_guessed_format()
        .unwrap();
    let (w, h) = reader.into_dimensions().unwrap();
    assert_eq!((w, h), (30, 15));
}

#[tokio::test]
async fn test_crop_region_pixels() {
    let temp = tempdir().unwrap();
    let input_path = temp.path().join("crop_src.png");

    // Construct 16x16 image: Top-left 8x8 is pure red, rest is pure blue
    let mut img = RgbaImage::new(16, 16);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        if x < 8 && y < 8 {
            *pixel = image::Rgba([255, 0, 0, 255]);
        } else {
            *pixel = image::Rgba([0, 0, 255, 255]);
        }
    }
    DynamicImage::ImageRgba8(img)
        .save_with_format(&input_path, ImageFormat::Png)
        .unwrap();

    let out_dir = temp.path().join("out_crop");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Crop,
        inputs: vec![input_path.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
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
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    let out_file = &result.outputs[0];
    let decoded = image::open(out_file).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (8, 8));

    // Verify every pixel in cropped region is pure red
    let rgba = decoded.to_rgba8();
    for (_, _, pixel) in rgba.enumerate_pixels() {
        assert_eq!(*pixel, image::Rgba([255, 0, 0, 255]));
    }
}

#[tokio::test]
async fn test_crop_out_of_bounds_rejected() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "crop_bounds.png", ImageFormat::Png, 16, 16);
    let out_dir = temp.path().join("out_crop_err");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Crop,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Crop(CropOptions {
            x: 10,
            y: 10,
            width: 10,
            height: 10, // 10+10 = 20 > 16
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Failed);
    assert!(result.outputs.is_empty());
    assert!(!result.errors.is_empty());
}

#[tokio::test]
async fn test_rotate_angles() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "rot.png", ImageFormat::Png, 20, 10);
    let backend = ImageBackend::new();

    let angles = [
        (RotateAngle::Cw90, (10, 20)),
        (RotateAngle::Rotate180, (20, 10)),
        (RotateAngle::Ccw90, (10, 20)),
    ];

    for (angle, expected_dims) in angles {
        let out_dir = temp.path().join(format!("out_{angle:?}"));
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Rotate,
            inputs: vec![input.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Rotate(RotateOptions { angle }),
        };

        let (ctx, _rx) = make_test_context();
        let result = backend.execute(req, ctx).await;

        assert_eq!(result.status, JobStatus::Completed);
        let out_file = &result.outputs[0];
        let reader = ImageReader::open(out_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        let dims = reader.into_dimensions().unwrap();
        assert_eq!(dims, expected_dims);
    }
}

#[tokio::test]
async fn test_decoded_pixel_defense() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "defense.png", ImageFormat::Png, 10, 10);
    let out_dir = temp.path().join("out_defense");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Resize,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Resize(ResizeOptions {
            width: Some(100_000), // Exceeds MAX_IMAGE_DIMENSION (16,384)
            height: Some(100_000),
            maintain_aspect: false,
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Failed);
    assert!(result.outputs.is_empty());
}
