use std::fs;

use entropy_core::capabilities::OperationId;
#[cfg(unix)]
use entropy_core::jobs::JobError;
use entropy_core::jobs::{
    ArchiveFormat, CollisionPolicy, ConvertFormat, CreateArchiveOptions, ExtractArchiveOptions,
    JobId, JobRequest, JobStatus, OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::ArchiveBackend;
#[cfg(unix)]
use super::super::ArchiveError;
use super::{sample_spec, test_context};

#[tokio::test]
async fn test_zip_round_trip() {
    let temp = tempdir().unwrap();
    let src_dir = temp.path().join("source");
    fs::create_dir_all(src_dir.join("sub")).unwrap();
    fs::write(src_dir.join("file1.txt"), b"Hello Zip Roundtrip 1").unwrap();
    fs::write(src_dir.join("sub/file2.txt"), b"Nested Zip Content").unwrap();

    let out_dir = temp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    // 1. Create Archive
    let create_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src_dir.clone()],
        output: sample_spec(&out_dir),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };

    let res = backend.execute(create_req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);
    let archive_path = &res.outputs[0];
    assert!(archive_path.exists());

    // 2. Extract Archive
    let extract_dir = temp.path().join("extracted");
    let (ctx2, _) = test_context();

    let extract_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![archive_path.clone()],
        output: sample_spec(&extract_dir),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: extract_dir.clone(),
        }),
    };

    let res2 = backend.execute(extract_req, ctx2).await;
    assert_eq!(res2.status, JobStatus::Completed);

    // Verify contents
    let extracted_file1 = extract_dir.join("source/file1.txt");
    let extracted_file2 = extract_dir.join("source/sub/file2.txt");
    assert_eq!(
        fs::read(&extracted_file1).unwrap(),
        b"Hello Zip Roundtrip 1"
    );
    assert_eq!(fs::read(&extracted_file2).unwrap(), b"Nested Zip Content");
}

#[tokio::test]
async fn test_tar_round_trip() {
    let temp = tempdir().unwrap();
    let src_dir = temp.path().join("source");
    fs::create_dir_all(src_dir.join("sub")).unwrap();
    fs::write(src_dir.join("tar_test.txt"), b"Hello Tar Roundtrip").unwrap();
    fs::write(src_dir.join("sub/deep.txt"), b"Tar deep data").unwrap();

    let out_dir = temp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let create_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src_dir.clone()],
        output: sample_spec(&out_dir),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Tar,
            compression_level: None,
        }),
    };

    let res = backend.execute(create_req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    let archive_path = &res.outputs[0];

    let extract_dir = temp.path().join("extracted_tar");
    let (ctx2, _) = test_context();

    let extract_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![archive_path.clone()],
        output: sample_spec(&extract_dir),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: extract_dir.clone(),
        }),
    };

    let res2 = backend.execute(extract_req, ctx2).await;
    assert_eq!(res2.status, JobStatus::Completed);

    assert_eq!(
        fs::read(extract_dir.join("source/tar_test.txt")).unwrap(),
        b"Hello Tar Roundtrip"
    );
    assert_eq!(
        fs::read(extract_dir.join("source/sub/deep.txt")).unwrap(),
        b"Tar deep data"
    );
}

#[tokio::test]
async fn test_tar_gz_round_trip() {
    let temp = tempdir().unwrap();
    let src_dir = temp.path().join("source");
    fs::create_dir_all(src_dir.join("nested")).unwrap();
    fs::write(src_dir.join("compressed.txt"), b"TAR GZ test payload").unwrap();

    let out_dir = temp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let create_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src_dir.clone()],
        output: sample_spec(&out_dir),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::TarGz,
            compression_level: Some(9),
        }),
    };

    let res = backend.execute(create_req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    let archive_path = &res.outputs[0];

    let extract_dir = temp.path().join("extracted_gz");
    let (ctx2, _) = test_context();

    let extract_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractArchive,
        inputs: vec![archive_path.clone()],
        output: sample_spec(&extract_dir),
        options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
            destination: extract_dir.clone(),
        }),
    };

    let res2 = backend.execute(extract_req, ctx2).await;
    assert_eq!(res2.status, JobStatus::Completed);

    assert_eq!(
        fs::read(extract_dir.join("source/compressed.txt")).unwrap(),
        b"TAR GZ test payload"
    );
}

#[tokio::test]
async fn test_deterministic_zip_creation() {
    let temp = tempdir().unwrap();
    let src = temp.path().join("dir");
    fs::create_dir_all(src.join("b_dir")).unwrap();
    fs::create_dir_all(src.join("a_dir")).unwrap();
    fs::write(src.join("b_dir/file_b.txt"), b"B content").unwrap();
    fs::write(src.join("a_dir/file_a.txt"), b"A content").unwrap();

    let out1 = temp.path().join("out1");
    let out2 = temp.path().join("out2");
    fs::create_dir_all(&out1).unwrap();
    fs::create_dir_all(&out2).unwrap();

    let backend = ArchiveBackend::new();

    let (ctx1, _) = test_context();
    let req1 = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src.clone()],
        output: sample_spec(&out1),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };
    let res1 = backend.execute(req1, ctx1).await;
    assert_eq!(res1.status, JobStatus::Completed);

    let (ctx2, _) = test_context();
    let req2 = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src.clone()],
        output: sample_spec(&out2),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };
    let res2 = backend.execute(req2, ctx2).await;
    assert_eq!(res2.status, JobStatus::Completed);

    let bytes1 = fs::read(&res1.outputs[0]).unwrap();
    let bytes2 = fs::read(&res2.outputs[0]).unwrap();

    assert_eq!(
        blake3::hash(&bytes1),
        blake3::hash(&bytes2),
        "ZIP archives created from identical content must be bit-for-bit deterministic"
    );
}

#[tokio::test]
async fn test_deterministic_tar_creation() {
    let temp = tempdir().unwrap();
    let src = temp.path().join("dir");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("z.txt"), b"Z").unwrap();
    fs::write(src.join("a.txt"), b"A").unwrap();

    let out1 = temp.path().join("out1");
    let out2 = temp.path().join("out2");
    fs::create_dir_all(&out1).unwrap();
    fs::create_dir_all(&out2).unwrap();

    let backend = ArchiveBackend::new();

    let (ctx1, _) = test_context();
    let req1 = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src.clone()],
        output: sample_spec(&out1),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Tar,
            compression_level: None,
        }),
    };
    let res1 = backend.execute(req1, ctx1).await;
    assert_eq!(res1.status, JobStatus::Completed);

    let (ctx2, _) = test_context();
    let req2 = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src.clone()],
        output: sample_spec(&out2),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Tar,
            compression_level: None,
        }),
    };
    let res2 = backend.execute(req2, ctx2).await;
    assert_eq!(res2.status, JobStatus::Completed);

    let bytes1 = fs::read(&res1.outputs[0]).unwrap();
    let bytes2 = fs::read(&res2.outputs[0]).unwrap();

    assert_eq!(
        blake3::hash(&bytes1),
        blake3::hash(&bytes2),
        "TAR archives created from identical content must be bit-for-bit deterministic"
    );
}

#[tokio::test]
async fn test_create_archive_does_not_include_output_file() {
    let temp = tempdir().unwrap();
    let src_dir = temp.path().join("folder");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("a.txt"), b"data A").unwrap();

    // Target output is inside the folder being archived in src_dir

    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src_dir.clone()],
        output: OutputSpec {
            location: OutputLocation::Directory(src_dir.clone()),
            collision: CollisionPolicy::AutoRename,
            naming: OutputNaming {
                prefix: "inside".to_string(),
                suffix: "".to_string(),
                use_new_extension: true,
            },
        },
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);

    let created_path = &res.outputs[0];
    let inspection = backend.inspect_archive(created_path).unwrap();

    for entry in inspection.entries {
        assert!(
            !entry.name.ends_with("inside.zip"),
            "Archive must not contain itself: got {}",
            entry.name
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_create_archive_skips_nested_symlinks_without_following() {
    let temp = tempdir().unwrap();
    let src_dir = temp.path().join("src_symlink");
    fs::create_dir(&src_dir).unwrap();
    fs::write(src_dir.join("regular.txt"), b"Regular content").unwrap();

    let outside_file = temp.path().join("secret.txt");
    fs::write(&outside_file, b"CONFIDENTIAL").unwrap();
    let link = src_dir.join("symlink_to_secret.txt");
    std::os::unix::fs::symlink(&outside_file, &link).unwrap();
    let directory_link = src_dir.join("symlink_to_parent");
    std::os::unix::fs::symlink(temp.path(), &directory_link).unwrap();

    let out_dir = temp.path().join("out");
    let backend = ArchiveBackend::new();
    for format in [ArchiveFormat::Zip, ArchiveFormat::TarGz] {
        let (ctx, _) = test_context();
        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::CreateArchive,
            inputs: vec![src_dir.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::CreateArchive(CreateArchiveOptions {
                format,
                compression_level: Some(6),
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
        assert_eq!(res.errors, vec![JobError::ArchiveLinksSkipped { count: 2 }]);
        // Inspection rejects any link entry, including one pointing outside the archive.
        let inspection = backend.inspect_archive(&res.outputs[0]).unwrap();
        let names: Vec<_> = inspection
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["src_symlink", "src_symlink/regular.txt"]);
        assert_eq!(
            inspection.total_uncompressed_bytes,
            b"Regular content".len() as u64
        );
    }
    assert_eq!(fs::read_link(&link).unwrap(), outside_file);
    assert_eq!(fs::read_link(&directory_link).unwrap(), temp.path());
    assert_eq!(fs::read(&outside_file).unwrap(), b"CONFIDENTIAL");
    assert_eq!(
        fs::read(src_dir.join("regular.txt")).unwrap(),
        b"Regular content"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_create_archive_rejects_symlink_input() {
    let temp = tempdir().unwrap();
    let target = temp.path().join("secret.txt");
    fs::write(&target, b"CONFIDENTIAL").unwrap();
    let link = temp.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let out_dir = temp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let (ctx, _) = test_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![link.clone()],
        output: sample_spec(&out_dir),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };

    let res = ArchiveBackend::new().execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(res.outputs.is_empty());
    let expected: JobError = ArchiveError::SymlinkProhibited(link).into();
    assert_eq!(
        format!("{:?}", res.errors[0]),
        format!("{expected:?}"),
        "{:?}",
        res.errors
    );
    assert_eq!(fs::read_dir(&out_dir).unwrap().count(), 0);
}

#[tokio::test]
async fn test_convert_zip_to_tar_and_targz() {
    let temp = tempdir().unwrap();
    let src_dir = temp.path().join("source");
    fs::create_dir(&src_dir).unwrap();

    let zip_out = temp.path().join("zip_out");
    fs::create_dir(&zip_out).unwrap();
    let backend = ArchiveBackend::new();
    let (ctx, _) = test_context();

    let create_req = JobRequest {
        id: JobId::new(),
        operation: OperationId::CreateArchive,
        inputs: vec![src_dir],
        output: sample_spec(&zip_out),
        options: OperationOptions::CreateArchive(CreateArchiveOptions {
            format: ArchiveFormat::Zip,
            compression_level: Some(6),
        }),
    };
    let res = backend.execute(create_req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    let zip_path = res.outputs[0].clone();
    let zip_hash_before = blake3::hash(&fs::read(&zip_path).unwrap());

    // Convert ZIP to TAR and TAR.GZ
    for (fmt, ext) in [
        (ConvertFormat::Tar, "tar"),
        (ConvertFormat::TarGz, "tar.gz"),
    ] {
        let (ctx, _) = test_context();
        let out_dir = temp.path().join(format!("conv_{ext}"));
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![zip_path.clone()],
            output: sample_spec(&out_dir),
            options: OperationOptions::Convert(entropy_core::jobs::ConvertOptions {
                format: fmt,
                quality: None,
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let out_file = &res.outputs[0];
        assert!(out_file.exists());
        assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

        // Source hash preserved
        assert_eq!(blake3::hash(&fs::read(&zip_path).unwrap()), zip_hash_before);
    }
}

#[tokio::test]
async fn empty_root_directory_round_trips_through_tar() {
    let temp = tempdir().unwrap();
    let empty = temp.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let out = temp.path().join("out");
    fs::create_dir(&out).unwrap();
    let (ctx, _) = test_context();
    let res = ArchiveBackend::new()
        .execute(
            JobRequest {
                id: JobId::new(),
                operation: OperationId::CreateArchive,
                inputs: vec![empty],
                output: sample_spec(&out),
                options: OperationOptions::CreateArchive(CreateArchiveOptions {
                    format: ArchiveFormat::Tar,
                    compression_level: None,
                }),
            },
            ctx,
        )
        .await;
    assert_eq!(res.status, JobStatus::Completed, "{:?}", res.errors);
    let info = ArchiveBackend::new()
        .inspect_archive(&res.outputs[0])
        .unwrap();
    assert_eq!(info.entries.len(), 1);
    assert!(info.entries[0].is_dir);
    assert_eq!(info.entries[0].name, "empty");
}
