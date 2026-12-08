use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressOptions, CompressionMode, JobId, JobRequest, JobStatus,
    OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use image::{ImageDecoder, ImageReader, RgbImage};
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;

use crate::bundle::EngineBundle;
use crate::scheduler::Backend;

use super::super::ImageBackend;
use super::super::test_support::make_test_context;
use super::{JpegMetadata, encode_jpeg};

fn create_metadata_jpeg(path: &Path) -> (Vec<u8>, Vec<u8>) {
    use little_exif::{exif_tag::ExifTag, ifd::ExifTagGroup, metadata::Metadata};
    let image = RgbImage::from_fn(192, 128, |x, y| {
        let seed = (x + 192 * y).wrapping_mul(0x9e3779b9);
        image::Rgb([(seed >> 9) as u8, (seed >> 17) as u8, (seed >> 24) as u8])
    });
    let mut thumbnail = Vec::new();
    encode_jpeg(
        &mut thumbnail,
        &RgbImage::from_pixel(8, 8, image::Rgb([180, 99, 23])).into(),
        85,
        JpegMetadata::default(),
    )
    .unwrap();
    let mut metadata = Metadata::new();
    metadata.set_tag(ExifTag::Make("Test Camera".to_owned()));
    metadata.set_tag(ExifTag::DateTimeOriginal("2025:02:03 04:05:06".to_owned()));
    metadata.set_tag(ExifTag::Orientation(vec![6]));
    metadata.set_tag(ExifTag::GPSLatitudeRef("N".to_owned()));
    let ifd = metadata.get_ifd_mut(ExifTagGroup::GENERIC, 1);
    ifd.set_tag(ExifTag::ThumbnailLength(vec![thumbnail.len() as u32]));
    ifd.set_tag(ExifTag::ThumbnailOffset(Vec::new(), thumbnail.clone()));
    let exif = metadata.encode().unwrap();
    assert!(
        exif.windows(thumbnail.len())
            .any(|bytes| bytes == thumbnail)
    );
    let icc = b"test RGB ICC profile payload".to_vec();
    encode_jpeg(
        fs::File::create(path).unwrap(),
        &image.into(),
        98,
        JpegMetadata {
            icc: Some(icc.clone()),
            exif: Some(exif),
        },
    )
    .unwrap();
    (icc, thumbnail)
}

#[tokio::test]
async fn test_compress_lossy_jpeg() {
    use little_exif::{exif_tag::ExifTag, metadata::Metadata};
    let temp = tempdir().unwrap();
    let input = temp.path().join("compress.jpg");
    let (icc, thumbnail) = create_metadata_jpeg(&input);
    let original = fs::read(&input).unwrap();
    let source_hash = blake3::hash(&original);
    let out_dir = temp.path().join("out_compress_jpg");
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
            mode: CompressionMode::Lossy { quality: 50 },
        }),
    };

    let (ctx, _rx) = make_test_context();
    let result = backend.execute(req, ctx).await;

    assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
    let out_file = &result.outputs[0];
    assert!(fs::metadata(out_file).unwrap().len() < original.len() as u64);
    let mut decoder = ImageReader::open(out_file).unwrap().into_decoder().unwrap();
    assert_eq!(decoder.dimensions(), (128, 192));
    assert_eq!(decoder.icc_profile().unwrap(), Some(icc));
    let exif = decoder.exif_metadata().unwrap().unwrap();
    assert!(
        !exif
            .windows(thumbnail.len())
            .any(|bytes| bytes == thumbnail)
    );
    let metadata =
        Metadata::new_from_vec(&exif, little_exif::filetype::FileExtension::TIFF).unwrap();
    for tag in [
        ExifTag::Orientation(vec![1]),
        ExifTag::DateTimeOriginal("2025:02:03 04:05:06".to_owned()),
        ExifTag::Make("Test Camera".to_owned()),
        ExifTag::GPSLatitudeRef("N".to_owned()),
    ] {
        assert_eq!(metadata.get_tag(&tag).next(), Some(&tag));
    }
    assert_eq!(metadata.get_max_generic_ifd_number(), 0);
    assert_eq!(blake3::hash(&fs::read(input).unwrap()), source_hash);
}

#[tokio::test]
#[ignore = "requires ENTROPY_IMAGE_TEST_BUNDLE pointing to a verified bundle with jpegtran"]
async fn test_remove_metadata_jpeg_strips_exif_and_icc() {
    let root = std::env::var_os("ENTROPY_IMAGE_TEST_BUNDLE").unwrap();
    let bundle = EngineBundle::from_install_root(root).unwrap();
    let backend = ImageBackend::with_bundle(Arc::new(bundle));
    let temp = tempdir().unwrap();
    let input = temp.path().join("original.jpg");
    create_metadata_jpeg(&input);
    let source_hash = blake3::hash(&fs::read(&input).unwrap());
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::RemoveMetadata,
        inputs: vec![input.clone()],
        output: OutputSpec {
            location: OutputLocation::SameDirectory,
            collision: CollisionPolicy::Fail,
            naming: OutputNaming {
                suffix: "_stripped".into(),
                ..OutputNaming::default()
            },
        },
        options: OperationOptions::RemoveMetadata,
    };
    let result = backend.execute(req, make_test_context().0).await;
    assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
    let mut decoder = ImageReader::open(&result.outputs[0])
        .unwrap()
        .into_decoder()
        .unwrap();
    assert_eq!(decoder.dimensions(), (128, 192));
    assert!(decoder.exif_metadata().unwrap().is_none());
    assert!(decoder.icc_profile().unwrap().is_none());
    assert_eq!(blake3::hash(&fs::read(input).unwrap()), source_hash);
}
