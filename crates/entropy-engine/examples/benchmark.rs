// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reproducible local processing benchmark for representative pure-Rust paths.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ArchiveFormat, CollisionPolicy, ConvertFormat, ConvertOptions, CreateArchiveOptions, JobId,
    JobRequest, JobStatus, OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use entropy_engine::archive::ArchiveBackend;
use entropy_engine::image_backend::ImageBackend;
use entropy_engine::pdf_organizer::OrganizerDocument;
use entropy_engine::{Backend, JobContext};
use image::{ImageBuffer, Rgba};
use serde_json::json;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn context() -> JobContext {
    let (sender, _receiver) = tokio::sync::mpsc::channel(64);
    JobContext::new(CancellationToken::new(), sender)
}

fn output(directory: &Path) -> OutputSpec {
    OutputSpec {
        location: OutputLocation::Directory(directory.to_path_buf()),
        collision: CollisionPolicy::Fail,
        naming: OutputNaming::default(),
    }
}

fn peak_rss_kib() -> Option<u64> {
    fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn require_completed(label: &str, status: JobStatus, errors: &[entropy_core::jobs::JobError]) {
    if status != JobStatus::Completed {
        panic!("{label} benchmark failed: {errors:?}");
    }
}

#[tokio::main]
async fn main() {
    let workspace = tempdir().expect("benchmark workspace");

    let image_path = workspace.path().join("representative.png");
    let image: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(2048, 2048, |x, y| {
        Rgba([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8, 255])
    });
    image.save(&image_path).expect("write benchmark image");
    let image_bytes = fs::metadata(&image_path).expect("image metadata").len();
    let image_output = workspace.path().join("image-output");
    fs::create_dir(&image_output).expect("image output directory");
    let image_request = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![image_path],
        output: output(&image_output),
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::WebP,
            quality: Some(82),
        }),
    };
    let started = Instant::now();
    let image_result = ImageBackend::new().execute(image_request, context()).await;
    let image_seconds = started.elapsed().as_secs_f64();
    require_completed("image", image_result.status, &image_result.errors);

    let archive_source = workspace.path().join("archive-source");
    fs::create_dir(&archive_source).expect("archive source directory");
    let mut archive_input_bytes = 0_u64;
    for index in 0..100_u32 {
        let data = vec![(index % 251) as u8; 64 * 1024];
        archive_input_bytes += data.len() as u64;
        fs::write(archive_source.join(format!("file-{index:03}.bin")), data)
            .expect("write archive input");
    }
    let archive_output = workspace.path().join("archive-output");
    fs::create_dir(&archive_output).expect("archive output directory");
    let archive_request = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![archive_source],
        output: output(&archive_output),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };
    let started = Instant::now();
    let archive_result = ArchiveBackend::new()
        .execute(archive_request, context())
        .await;
    let archive_seconds = started.elapsed().as_secs_f64();
    require_completed("archive", archive_result.status, &archive_result.errors);

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sample.pdf");
    let pdf_output = workspace.path().join("organized.pdf");
    let started = Instant::now();
    let mut organizer = OrganizerDocument::new();
    organizer
        .import(&fixture, &HashMap::new())
        .expect("import PDF fixture");
    organizer.select_all();
    organizer.rotate_selection(90).expect("rotate PDF pages");
    organizer.export(&pdf_output).expect("export PDF fixture");
    let pdf_seconds = started.elapsed().as_secs_f64();

    let result = json!({
        "environment": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "logical_cpus": std::thread::available_parallelism().map(usize::from).unwrap_or(1),
        },
        "image_webp": {
            "input_bytes": image_bytes,
            "seconds": image_seconds,
            "throughput_mib_per_second": image_bytes as f64 / 1_048_576.0 / image_seconds,
            "output_bytes": image_result.outputs.first().and_then(|path| fs::metadata(path).ok()).map(|meta| meta.len()),
        },
        "archive_zip": {
            "input_bytes": archive_input_bytes,
            "seconds": archive_seconds,
            "throughput_mib_per_second": archive_input_bytes as f64 / 1_048_576.0 / archive_seconds,
            "output_bytes": archive_result.outputs.first().and_then(|path| fs::metadata(path).ok()).map(|meta| meta.len()),
        },
        "pdf_organizer": {
            "pages": 3,
            "seconds": pdf_seconds,
            "output_bytes": fs::metadata(pdf_output).expect("PDF output metadata").len(),
        },
        "peak_rss_kib": peak_rss_kib(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&result).expect("serialize benchmark")
    );
}
