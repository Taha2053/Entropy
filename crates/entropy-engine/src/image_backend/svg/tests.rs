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

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn svgz_within_limit_renders() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("small.svg");
    fs::write(
        &path,
        gzip(br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="3"/>"#),
    )
    .unwrap();
    let image = super::load_svg_image(&path).expect("small svgz loads");
    assert_eq!((image.width(), image.height()), (4, 3));
}

#[test]
fn svgz_expanding_past_limit_is_rejected() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("bomb.svg");
    let mut text = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1">"#.to_vec();
    text.resize(text.len() + (super::MAX_SVG_TEXT_BYTES as usize) + 1, b' ');
    text.extend_from_slice(b"</svg>");
    fs::write(&path, gzip(&text)).unwrap();
    drop(text);
    let error = super::load_svg_image(&path).expect_err("bomb rejected");
    assert!(
        matches!(error, entropy_core::jobs::JobError::ValidationFailed { .. }),
        "{error:?}"
    );
}
