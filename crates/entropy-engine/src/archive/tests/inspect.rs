use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{JobId, JobRequest, JobStatus, OperationOptions};
use flate2::Compression;
use tar::{Builder, EntryType, Header};
use tempfile::tempdir;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::scheduler::Backend;

use super::super::{ArchiveBackend, ArchiveInspectionFormat, ArchiveLimits};
use super::{sample_spec, test_context};

#[tokio::test]
async fn test_inspect_archive() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let zip_fixture = fixtures_dir.join("archive.zip");
    let tar_fixture = fixtures_dir.join("archive.tar");
    let gz_fixture = fixtures_dir.join("sample.txt.gz");

    let backend = ArchiveBackend::new();

    if zip_fixture.exists() {
        let info = backend.inspect_archive(&zip_fixture).unwrap();
        assert_eq!(info.format, ArchiveInspectionFormat::Zip);
        assert!(info.entry_count > 0);
        assert!(info.total_uncompressed_bytes > 0);
    }

    if tar_fixture.exists() {
        let info = backend.inspect_archive(&tar_fixture).unwrap();
        assert_eq!(info.format, ArchiveInspectionFormat::Tar);
        assert!(info.entry_count > 0);
    }

    if gz_fixture.exists() {
        let info = backend.inspect_archive(&gz_fixture).unwrap();
        assert_eq!(info.entry_count, 1);
        assert!(info.total_uncompressed_bytes > 0);
    }
}

#[test]
fn pax_size_override_is_bounded_before_tar_reads_body() {
    let temp = tempdir().unwrap();
    let tar_path = temp.path().join("pax.tar");
    let mut builder = Builder::new(File::create(&tar_path).unwrap());
    let record = b"15 size=100000\n";
    let mut pax = Header::new_ustar();
    pax.set_entry_type(EntryType::XHeader);
    pax.set_size(record.len() as u64);
    builder
        .append_data(&mut pax, "PaxHeaders/big.bin", &record[..])
        .unwrap();
    let mut file = Header::new_ustar();
    file.set_entry_type(EntryType::Regular);
    file.set_size(0);
    builder
        .append_data(&mut file, "big.bin", io::empty())
        .unwrap();
    builder.finish().unwrap();

    let backend = ArchiveBackend::with_limits(ArchiveLimits {
        max_entry_bytes: 1024,
        ..ArchiveLimits::default()
    });
    let error = backend.inspect_archive(&tar_path).unwrap_err();
    assert!(
        error.to_string().contains("TAR entry exceeds quota"),
        "{error}"
    );
}

fn gzip_member(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn gzip_inspection_drains_every_member_and_checks_crc() {
    let temp = tempdir().unwrap();
    let valid = temp.path().join("joined.txt.gz");
    let mut bytes = gzip_member(b"hello ");
    let second = gzip_member(b"world");
    bytes.extend_from_slice(&second);
    fs::write(&valid, &bytes).unwrap();
    let info = ArchiveBackend::new().inspect_archive(&valid).unwrap();
    assert_eq!(info.format, ArchiveInspectionFormat::Gzip);
    assert_eq!(info.total_uncompressed_bytes, 11);
    assert_eq!(info.entries[0].name, "joined.txt");

    // Corrupt the CRC of the second member only.
    let crc = bytes.len() - 8;
    bytes[crc] ^= 0xff;
    let corrupt = temp.path().join("corrupt.txt.gz");
    fs::write(&corrupt, &bytes).unwrap();
    assert!(ArchiveBackend::new().inspect_archive(&corrupt).is_err());
}

#[test]
fn tar_inside_gzip_is_reported_as_tar_gz() {
    let temp = tempdir().unwrap();
    let mut builder = Builder::new(Vec::new());
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_size(3);
    header.set_mode(0o644);
    builder
        .append_data(&mut header, "a.txt", &b"abc"[..])
        .unwrap();
    let tar = builder.into_inner().unwrap();
    // Neutral name: detection must come from the decoded header, not the extension.
    let path = temp.path().join("payload.gz");
    fs::write(&path, gzip_member(&tar)).unwrap();
    let info = ArchiveBackend::new().inspect_archive(&path).unwrap();
    assert_eq!(info.format, ArchiveInspectionFormat::TarGz);
    assert_eq!(info.entries[0].name, "a.txt");
}

#[tokio::test]
async fn inspect_publishes_json_report() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("report.zip");
    let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
    zip.start_file("inner.txt", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"inner").unwrap();
    zip.finish().unwrap();
    let reports = temp.path().join("reports");
    let (ctx, _) = test_context();
    let res = ArchiveBackend::new()
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::Inspect,
                inputs: vec![zip_path],
                output: sample_spec(&reports),
                options: OperationOptions::Inspect,
            },
            ctx,
        )
        .await;
    assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&res.outputs[0]).unwrap()).unwrap();
    assert_eq!(report[0]["inspection"]["format"], "Zip");
    assert_eq!(report[0]["inspection"]["entries"][0]["name"], "inner.txt");
    assert_eq!(
        report[0]["inspection"]["entries"][0]["uncompressed_size"],
        5
    );
}
