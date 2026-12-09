use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::Path;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    ExtractArchiveOptions, JobError, JobId, JobRequest, JobStatus, OperationOptions,
};
use tar::{Builder, EntryType, Header};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;
use zip::read::ZipArchive;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::scheduler::{Backend, JobContext};

use super::super::{ArchiveBackend, ArchiveLimits};
use super::{sample_spec, test_context};

#[tokio::test]
async fn test_reject_fixture_traversal_zip() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let fixture = fixtures_dir.join("traversal.zip");

    if !fixture.exists() {
        eprintln!("Fixture traversal.zip not found, skipping fixture test");
        return;
    }

    let temp = tempdir().unwrap();
    let dest = temp.path().join("escaped");

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![fixture],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none());
}

#[tokio::test]
async fn test_skip_fixture_symlink_tar() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let fixture = fixtures_dir.join("symlink.tar");

    if !fixture.exists() {
        eprintln!("Fixture symlink.tar not found, skipping fixture test");
        return;
    }

    let temp = tempdir().unwrap();
    let dest = temp.path().join("symlink_out");

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![fixture],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 2 }]);
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
}

#[tokio::test]
async fn test_reject_fixture_quota_bomb_zip() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let fixture = fixtures_dir.join("quota_bomb.zip");

    if !fixture.exists() {
        eprintln!("Fixture quota_bomb.zip not found, skipping fixture test");
        return;
    }

    let temp = tempdir().unwrap();
    let dest = temp.path().join("bomb_out");

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![fixture],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none());
}

#[tokio::test]
async fn test_reject_duplicate_entries() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("duplicate.zip");

    // Create a valid zip with distinct equal-length filenames, then patch raw bytes to duplicate
    {
        let file = File::create(&zip_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opt = SimpleFileOptions::default();
        zip.start_file("file_1.txt", opt).unwrap();
        zip.write_all(b"first").unwrap();
        zip.start_file("file_2.txt", opt).unwrap();
        zip.write_all(b"second").unwrap();
        zip.finish().unwrap();
    }

    // Patch occurrences of "file_2.txt" to "file_1.txt" in raw zip bytes
    let mut zip_bytes = fs::read(&zip_path).unwrap();
    let from_bytes = b"file_2.txt";
    let to_bytes = b"file_1.txt";
    let mut i = 0;
    while i + from_bytes.len() <= zip_bytes.len() {
        if &zip_bytes[i..i + from_bytes.len()] == from_bytes {
            zip_bytes[i..i + from_bytes.len()].copy_from_slice(to_bytes);
            i += from_bytes.len();
        } else {
            i += 1;
        }
    }
    fs::write(&zip_path, &zip_bytes).unwrap();

    let has_duplicate_names = {
        let file = File::open(&zip_path).unwrap();
        let archive = ZipArchive::new(BufReader::new(file)).unwrap();
        archive.has_duplicate_names()
    };
    assert!(has_duplicate_names);

    let dest = temp.path().join("dup_out");
    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![zip_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists());
}

#[tokio::test]
async fn test_no_overwrite_existing_file() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("test.zip");

    {
        let file = File::create(&zip_path).unwrap();
        let mut zip = ZipWriter::new(file);
        zip.start_file("existing.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"ARCHIVE VERSION").unwrap();
        zip.finish().unwrap();
    }

    let dest = temp.path().join("dest_existing");
    fs::create_dir_all(&dest).unwrap();
    let target_file = dest.join("existing.txt");
    fs::write(&target_file, b"PREEXISTING VERSION").unwrap();

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![zip_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);

    // Invariant: original file preserved and not overwritten
    assert_eq!(
        fs::read_to_string(&target_file).unwrap(),
        "PREEXISTING VERSION"
    );
}

#[tokio::test]
async fn test_cancellation_cleans_partial_extraction() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("cancel_test.zip");

    {
        let file = File::create(&zip_path).unwrap();
        let mut zip = ZipWriter::new(file);
        for i in 0..100 {
            zip.start_file(format!("file_{i}.txt"), SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"data").unwrap();
        }
        zip.finish().unwrap();
    }

    let dest = temp.path().join("cancelled_dest");
    let backend = ArchiveBackend::new();

    let cancel_token = CancellationToken::new();
    let (tx, _) = tokio::sync::mpsc::channel(64);
    let ctx = JobContext::new(cancel_token.clone(), tx);

    // Cancel immediately
    cancel_token.cancel();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![zip_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Cancelled);
    assert!(!dest.exists());
}

#[tokio::test]
async fn test_custom_quota_exceeded() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("quota_test.zip");

    {
        let file = File::create(&zip_path).unwrap();
        let mut zip = ZipWriter::new(file);
        zip.start_file("large.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&[b'A'; 2000]).unwrap();
        zip.finish().unwrap();
    }

    // Limit single entry to 100 bytes
    let custom_limits = ArchiveLimits {
        max_entry_bytes: 100,
        ..ArchiveLimits::default()
    };
    let backend = ArchiveBackend::with_limits(custom_limits);

    let dest = temp.path().join("quota_out");
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![zip_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists());
}

#[tokio::test]
async fn test_extract_tar_skips_symlink_and_hardlink() {
    let temp = tempdir().unwrap();
    let tar_path = temp.path().join("links.tar");
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, b"untouched").unwrap();
    {
        let mut tar = Builder::new(File::create(&tar_path).unwrap());
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "sym", "../outside.txt")
            .unwrap();
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Link);
        header.set_size(0);
        tar.append_link(&mut header, "hard", "target.txt").unwrap();
        let mut header = Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        tar.append_data(&mut header, "target.txt", &b"data"[..])
            .unwrap();
        tar.finish().unwrap();
    }

    let dest = temp.path().join("tar_out");
    let (ctx, _) = test_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![tar_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = ArchiveBackend::new().execute(req.clone(), ctx).await;
    assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
    assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 2 }]);
    assert_eq!(fs::read(dest.join("target.txt")).unwrap(), b"data");
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
    assert_eq!(fs::read(outside).unwrap(), b"untouched");

    let limited_dest = temp.path().join("limited_tar_out");
    let (ctx, _) = test_context();
    let limited = ArchiveBackend::with_limits(ArchiveLimits {
        max_files: 2,
        ..ArchiveLimits::default()
    });
    let limited_result = limited
        .execute(
            JobRequest {
                options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                    destination: limited_dest.clone(),
                }),
                ..req
            },
            ctx,
        )
        .await;
    assert_eq!(limited_result.status, JobStatus::Failed);
    assert!(!limited_dest.exists());
}

#[tokio::test]
async fn test_extract_zip_skips_symlink_but_still_bounds_its_payload() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("links.zip");
    {
        let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
        zip.add_symlink("sym", "../outside.txt", SimpleFileOptions::default())
            .unwrap();
        zip.start_file("regular.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"data").unwrap();
        zip.finish().unwrap();
    }

    let dest = temp.path().join("zip_out");
    let (ctx, _) = test_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![zip_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };
    let res = ArchiveBackend::new().execute(req.clone(), ctx).await;
    assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
    assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 1 }]);
    assert_eq!(fs::read(dest.join("regular.txt")).unwrap(), b"data");
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);

    let limited_dest = temp.path().join("limited_zip_out");
    let (ctx, _) = test_context();
    let limited = ArchiveBackend::with_limits(ArchiveLimits {
        max_entry_bytes: 4,
        ..ArchiveLimits::default()
    });
    let limited_result = limited
        .execute(
            JobRequest {
                options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                    destination: limited_dest.clone(),
                }),
                ..req
            },
            ctx,
        )
        .await;
    assert_eq!(limited_result.status, JobStatus::Failed);
    assert!(!limited_dest.exists());
}

#[tokio::test]
async fn test_reject_synthetic_tar_device() {
    let temp = tempdir().unwrap();
    let tar_path = temp.path().join("malicious_device.tar");

    {
        let file = File::create(&tar_path).unwrap();
        let mut tar = Builder::new(file);
        let mut header = Header::new_gnu();
        header.set_path("evil_dev").unwrap();
        header.set_size(0);
        header.set_entry_type(EntryType::Char);
        header.set_cksum();
        tar.append_data(&mut header, "evil_dev", io::empty())
            .unwrap();
        tar.finish().unwrap();
    }

    let dest = temp.path().join("device_out");
    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![tar_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists());
}

#[tokio::test]
async fn test_reject_synthetic_tar_traversal() {
    let temp = tempdir().unwrap();
    let tar_path = temp.path().join("malicious_traversal.tar");

    {
        let file = File::create(&tar_path).unwrap();
        let mut tar = Builder::new(file);
        let mut header = Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        header.set_entry_type(EntryType::Regular);

        // Set the path directly in the header bytes without triggering tar crate's path validation
        let bytes = header.as_mut_bytes();
        let evil_path = b"../../escaped.txt";
        bytes[..evil_path.len()].copy_from_slice(evil_path);
        bytes[evil_path.len()] = 0;
        header.set_cksum();

        tar.append(&header, &b"evil"[..]).unwrap();
        tar.finish().unwrap();
    }

    let dest = temp.path().join("traversal_out");
    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![tar_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists());
}

#[tokio::test]
async fn test_reject_synthetic_tar_duplicate() {
    let temp = tempdir().unwrap();
    let tar_path = temp.path().join("duplicate.tar");

    {
        let file = File::create(&tar_path).unwrap();
        let mut tar = Builder::new(file);
        let mut h1 = Header::new_gnu();
        h1.set_path("duplicate.txt").unwrap();
        h1.set_size(4);
        h1.set_mode(0o644);
        h1.set_cksum();
        tar.append(&h1, &b"one1"[..]).unwrap();

        let mut h2 = Header::new_gnu();
        h2.set_path("duplicate.txt").unwrap();
        h2.set_size(4);
        h2.set_mode(0o644);
        h2.set_cksum();
        tar.append(&h2, &b"two2"[..]).unwrap();
        tar.finish().unwrap();
    }

    let dest = temp.path().join("tar_dup_out");
    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![tar_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists());
}

#[tokio::test]
async fn extraction_never_replaces_existing_empty_directory() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("one.zip");
    let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
    zip.start_file("one.txt", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"1").unwrap();
    zip.finish().unwrap();
    let dest = temp.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let (ctx, _) = test_context();
    let res = ArchiveBackend::new()
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractArchive,
                inputs: vec![zip_path],
                output: sample_spec(&dest),
                options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                    destination: dest.clone(),
                }),
            },
            ctx,
        )
        .await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(
        matches!(res.errors[0], JobError::OutputCollision { .. }),
        "{:?}",
        res.errors
    );
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
}

#[tokio::test]
async fn zip_with_end_record_hidden_in_comment_is_rejected() {
    let temp = tempdir().unwrap();
    let zip_path = temp.path().join("stray_eocd.zip");
    let mut bytes = {
        let mut zip = ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("a.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"a").unwrap();
        zip.finish().unwrap().into_inner()
    };
    // Stray end record claiming a huge directory, plus one pad byte so only the
    // zip crate's looser scan (not an exact-EOF match) would pick it.
    let mut stray = b"PK\x05\x06".to_vec();
    stray.extend_from_slice(&[0, 0, 0, 0]);
    stray.extend_from_slice(&0xfff0u16.to_le_bytes());
    stray.extend_from_slice(&0xfff0u16.to_le_bytes());
    stray.extend_from_slice(&[0; 10]);
    stray.push(0);
    let comment_len = bytes.len() - 2;
    bytes[comment_len..].copy_from_slice(&(stray.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&stray);
    fs::write(&zip_path, bytes).unwrap();

    let dest = temp.path().join("out");
    let (ctx, _) = test_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![zip_path],
        output: sample_spec(&dest),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: dest.clone(),
        }),
    };
    let res = ArchiveBackend::new().execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(!dest.exists());
}
