use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use entropy_core::jobs::JobProgress;
use image::{DynamicImage, ImageFormat, RgbaImage};
use tokio_util::sync::CancellationToken;

use crate::scheduler::JobContext;

pub(super) fn make_test_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    (JobContext::new(CancellationToken::new(), tx), rx)
}

pub(super) fn create_test_image(
    dir: &Path,
    name: &str,
    format: ImageFormat,
    width: u32,
    height: u32,
) -> PathBuf {
    let path = dir.join(name);
    let mut img = RgbaImage::new(width, height);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / width.max(1)) as u8;
        let g = ((y * 255) / height.max(1)) as u8;
        let b = 128u8;
        *pixel = image::Rgba([r, g, b, 255]);
    }
    let dyn_img = DynamicImage::ImageRgba8(img);
    let file = fs::File::create(&path).unwrap();
    let mut writer = BufWriter::new(file);
    dyn_img.write_to(&mut writer, format).unwrap();
    writer.flush().unwrap();
    path
}
