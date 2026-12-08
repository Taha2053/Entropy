use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, OperationOptions, OutputLocation,
    OutputNaming, OutputSpec,
};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use super::super::pipeline::process_single_image;

#[test]
fn test_compress_tiff_preserves_16_bit_pixels_and_source() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("large.tiff");
    let pixels: image::ImageBuffer<image::Luma<u16>, Vec<u16>> =
        image::ImageBuffer::from_fn(192, 128, |x, y| image::Luma([(100 * x + 7 * y) as u16]));
    pixels.save(&input).unwrap();
    let source = fs::read(&input).unwrap();
    let output = process_single_image(
        &input,
        OperationId::Compress,
        &OperationOptions::Compress(CompressOptions {
            mode: CompressionMode::Lossless,
        }),
        &OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::Fail,
            naming: OutputNaming {
                suffix: "_compressed".into(),
                ..OutputNaming::default()
            },
        },
        None,
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(fs::metadata(&output).unwrap().len() < source.len() as u64);
    assert_eq!(image::open(output).unwrap().into_luma16(), pixels);
    assert_eq!(
        blake3::hash(&fs::read(input).unwrap()),
        blake3::hash(&source)
    );
}
