use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, ConvertOptions, JobId, JobRequest, JobStatus, OperationOptions,
    OutputLocation, OutputNaming, OutputSpec,
};
use image::{ImageFormat, ImageReader};
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::make_test_context;

#[tokio::test]
async fn test_convert_svg_input_to_raster_formats() {
    let temp = tempdir().unwrap();
    let svg_path = temp.path().join("test_logo.svg");
    let svg_content = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <rect width="64" height="64" fill="#3157D5"/>
        <circle cx="32" cy="32" r="20" fill="#ffffff"/>
    </svg>"##;
    fs::write(&svg_path, svg_content).unwrap();

    let backend = ImageBackend::new();

    for (target_fmt, expected_fmt, ext) in [
        (ConvertFormat::Png, ImageFormat::Png, "png"),
        (ConvertFormat::Jpeg, ImageFormat::Jpeg, "jpg"),
        (ConvertFormat::WebP, ImageFormat::WebP, "webp"),
        (ConvertFormat::Bmp, ImageFormat::Bmp, "bmp"),
        (ConvertFormat::Tiff, ImageFormat::Tiff, "tiff"),
    ] {
        let out_dir = temp.path().join(format!("out_svg_{ext}"));
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![svg_path.clone()],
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
        let res = backend.execute(req, ctx).await;
        assert_eq!(
            res.status,
            JobStatus::Completed,
            "Failed converting SVG to {ext}"
        );
        assert_eq!(res.outputs.len(), 1);
        let out_file = &res.outputs[0];
        assert!(out_file.exists());

        let reader = ImageReader::open(out_file)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        assert_eq!(reader.format(), Some(expected_fmt));
    }
}
