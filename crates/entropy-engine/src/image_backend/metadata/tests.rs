use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, JobId, JobRequest, JobStatus, OperationOptions, OutputLocation, OutputNaming,
    OutputSpec,
};
use image::ImageFormat;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::{create_test_image, make_test_context};
use super::{edit_image_metadata, read_image_metadata};

#[tokio::test]
async fn test_remove_metadata() {
    let temp = tempdir().unwrap();
    let input = create_test_image(temp.path(), "meta.png", ImageFormat::Png, 16, 16);
    let out_dir = temp.path().join("out_meta");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ImageBackend::new();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::RemoveMetadata,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(out_dir),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::RemoveMetadata,
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    let out_file = &result.outputs[0];
    let original_img = image::open(&input).unwrap().to_rgba8();
    let stripped_img = image::open(out_file).unwrap().to_rgba8();

    assert_eq!(original_img.dimensions(), stripped_img.dimensions());
    assert_eq!(original_img.into_raw(), stripped_img.into_raw());
}

#[tokio::test]
async fn test_inspect_success_and_failure() {
    let temp = tempdir().unwrap();
    let valid_img = create_test_image(temp.path(), "inspect.png", ImageFormat::Png, 24, 18);
    let invalid_file = temp.path().join("corrupt.png");
    fs::write(&invalid_file, b"not a real image payload").unwrap();

    let backend = ImageBackend::new();

    // 1. Valid inspect
    let req_valid = JobRequest {
        id: JobId::new(),
        operation: OperationId::Inspect,
        inputs: vec![valid_img.clone()],
        output: OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Inspect,
    };

    assert!(backend.supports(&req_valid));
    let (ctx, mut rx) = make_test_context();
    let result = backend.execute(req_valid, ctx).await;

    assert_eq!(result.status, JobStatus::Completed);
    assert!(result.outputs.is_empty(), "Inspect must produce no outputs");
    assert!(result.errors.is_empty());
    assert_eq!(result.size_delta, None);

    // Progress message verified
    let mut found_inspection_msg = false;
    while let Ok(prog) = rx.try_recv() {
        if let Some(msg) = prog.current_item
            && msg.contains("24x18")
            && msg.contains("Png")
        {
            found_inspection_msg = true;
        }
    }
    assert!(found_inspection_msg);

    // 2. Corrupt inspect
    let req_corrupt = JobRequest {
        id: JobId::new(),
        operation: OperationId::Inspect,
        inputs: vec![invalid_file.clone()],
        output: OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming::default(),
        },
        options: OperationOptions::Inspect,
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req_corrupt, ctx).await;
    assert_eq!(result.status, JobStatus::Failed);
    assert_eq!(result.errors.len(), 1);
    assert!(result.outputs.is_empty());
}

#[test]
fn edit_metadata_writes_tags_and_keeps_pixels() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ["jpg", "png", "tiff"] {
        let input = dir.path().join(format!("photo.{ext}"));
        let img =
            image::RgbImage::from_fn(40, 30, |x, y| image::Rgb([x as u8 * 6, y as u8 * 8, 90]));
        img.save(&input).unwrap();
        let before = fs::read(&input).unwrap();
        let original_pixels = image::open(&input).unwrap().to_rgb8();
        let fields = entropy_core::jobs::MetadataFields {
            description: Some("Lake at dawn".into()),
            author: Some("Taha".into()),
            copyright: Some("CC BY 4.0".into()),
            date: Some("2026-11-15".into()),
            ..Default::default()
        };
        let options = OperationOptions::EditMetadata(fields.clone());
        let spec = OutputSpec {
            location: OutputLocation::Directory(dir.path().to_path_buf()),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming {
                prefix: String::new(),
                suffix: options.output_suffix(),
                use_new_extension: false,
            },
        };
        let out =
            edit_image_metadata(&input, &fields, &spec, None, &CancellationToken::new()).unwrap();
        assert_eq!(
            out.file_name().unwrap().to_str().unwrap(),
            format!("photo_metadata_edited.{ext}")
        );
        let read = read_image_metadata(&out);
        assert_eq!(read.description.as_deref(), Some("Lake at dawn"), "{ext}");
        assert_eq!(read.author.as_deref(), Some("Taha"), "{ext}");
        assert_eq!(read.copyright.as_deref(), Some("CC BY 4.0"), "{ext}");
        assert_eq!(read.date.as_deref(), Some("2026:11:15 00:00:00"), "{ext}");
        assert_eq!(
            image::open(&out).unwrap().to_rgb8(),
            original_pixels,
            "{ext} pixels"
        );
        assert_eq!(fs::read(&input).unwrap(), before, "{ext} source untouched");
    }
}
