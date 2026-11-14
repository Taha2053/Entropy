// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opt-in RAR4/RAR5 decode proof against a verified private engine bundle.
//!
//! Fixtures are libarchive v3.7.2 test archives (see tests/fixtures/rar/README.md).
//! Expected trees and BLAKE3 digests were produced independently with RARLAB
//! `unrar x`, not with the bundled bsdtar that Entropy decodes through.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ExtractArchiveOptions, JobId, JobRequest, JobResult, JobStatus,
    OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use entropy_engine::ProcessRunner;
use entropy_engine::archive::ArchiveBackend;
use entropy_engine::bundle::EngineBundle;
use entropy_engine::registry::BackendRegistry;
use entropy_engine::scheduler::{Backend, JobContext};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

/// (relative path, None for directory or Some((size, blake3 hex)) for file)
type Tree = &'static [(&'static str, Option<(u64, &'static str)>)];

const RAR4_COMPRESSED: Tree = &[
    (
        "LibarchiveAddingTest.odt",
        Some((
            32_618,
            "db0aa623ee48a12a04e873261dc9e6740a69ca3a3ba69c195cebcd9fd7180a71",
        )),
    ),
    (
        "random_data.bin",
        Some((
            1_048_576,
            "c11c786866c9cc47ed08cc6c6c6744bdd1bfef098d061479d37add30149b26f6",
        )),
    ),
];
const RAR4_STORED_DIRS: Tree = &[
    (
        "test.txt",
        Some((
            16,
            "93e78c9ce877370ecdaec614fa7a9cfc23a42906bc18e8e7e06ee84f69db2fa8",
        )),
    ),
    ("testdir", None),
    (
        "testdir/test.txt",
        Some((
            16,
            "93e78c9ce877370ecdaec614fa7a9cfc23a42906bc18e8e7e06ee84f69db2fa8",
        )),
    ),
    ("testemptydir", None),
    (
        "testshortcut.lnk",
        Some((
            441,
            "b29c07e3b724f0964e40604ed1c95bb28f6f8224e551d4cf441fb14513822271",
        )),
    ),
];
const RAR5_COMPRESSED: Tree = &[(
    "test.bin",
    Some((
        1200,
        "69cb850197fcd345cd4b66d2e3c6238115fcc5435a9bff569415db40976a468f",
    )),
)];
const RAR5_SOLID: Tree = &[
    (
        "test.bin",
        Some((
            1200,
            "69cb850197fcd345cd4b66d2e3c6238115fcc5435a9bff569415db40976a468f",
        )),
    ),
    (
        "test1.bin",
        Some((
            4096,
            "74a1b740170dbe8d6d3aa31bca30ae5b8e1ded8ebe06d1b364d2490fba6463a6",
        )),
    ),
    (
        "test2.bin",
        Some((
            4096,
            "aff1c17bf669d3761c3d200427d0b21c1abd111f0ebf8631102795a9480fb1ff",
        )),
    ),
    (
        "test3.bin",
        Some((
            4096,
            "ce2885b968c0ab4118756de222cb2b49f50064b74394cc58230d53fdafcbbfa4",
        )),
    ),
    (
        "test4.bin",
        Some((
            4096,
            "18e6b452543b02b3d728a92db499d2973757f46aba2cda0889d7f5dec4bfb320",
        )),
    ),
    (
        "test5.bin",
        Some((
            4096,
            "0de6a131e8ea2b639122bbf46891651ab1931ba35e2e157f4ee7d9de09023cfa",
        )),
    ),
    (
        "test6.bin",
        Some((
            4096,
            "02052167dca2440d399d201662c716093f58dff27ebc96b7c87778c7569bfd6f",
        )),
    ),
];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/rar")
        .join(name)
}

fn backend() -> ArchiveBackend {
    let root = PathBuf::from(
        std::env::var_os("ENTROPY_TEST_BUNDLE")
            .expect("set ENTROPY_TEST_BUNDLE to the absolute bundle root"),
    );
    let bundle = Arc::new(EngineBundle::open(&root).expect("open verified engine bundle"));
    BackendRegistry::require_engines(&bundle).expect("bundle provides required engines");
    ArchiveBackend::new_with_runner(Arc::new(ProcessRunner::new(bundle)))
}

fn context() -> JobContext {
    let (progress, _receiver) = tokio::sync::mpsc::channel(64);
    JobContext::new(CancellationToken::new(), progress)
}

fn request(
    input: &Path,
    out: &Path,
    operation: OperationId,
    options: OperationOptions,
) -> JobRequest {
    JobRequest {
        id: JobId::new(),
        operation,
        inputs: vec![input.to_path_buf()],
        output: OutputSpec {
            location: OutputLocation::Directory(out.to_path_buf()),
            collision: CollisionPolicy::Fail,
            naming: OutputNaming {
                prefix: String::new(),
                suffix: String::new(),
                use_new_extension: true,
            },
        },
        options,
    }
}

async fn inspect(backend: &ArchiveBackend, input: &Path, out: &Path) -> JobResult {
    backend
        .execute(
            request(input, out, OperationId::Inspect, OperationOptions::Inspect),
            context(),
        )
        .await
}

async fn extract(backend: &ArchiveBackend, input: &Path, dest: &Path) -> JobResult {
    backend
        .execute(
            request(
                input,
                dest.parent().unwrap(),
                OperationId::ExtractArchive,
                OperationOptions::ExtractArchive(ExtractArchiveOptions {
                    destination: dest.to_path_buf(),
                }),
            ),
            context(),
        )
        .await
}

fn actual_tree(root: &Path) -> BTreeMap<String, Option<(u64, String)>> {
    let mut tree = BTreeMap::new();
    for entry in walkdir::WalkDir::new(root).min_depth(1) {
        let entry = entry.unwrap();
        let file_type = entry.file_type();
        assert!(
            !file_type.is_symlink(),
            "symlink extracted: {}",
            entry.path().display()
        );
        let rel = entry
            .path()
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let value = if file_type.is_dir() {
            None
        } else {
            let bytes = fs::read(entry.path()).unwrap();
            Some((
                bytes.len() as u64,
                blake3::hash(&bytes).to_hex().to_string(),
            ))
        };
        tree.insert(rel, value);
    }
    tree
}

async fn assert_extracts(name: &str, expected: Tree) {
    let backend = backend();
    let source = fixture(name);
    let before = blake3::hash(&fs::read(&source).unwrap());
    let temp = tempdir().unwrap();

    let report_dir = temp.path().join("inspect");
    let result = inspect(&backend, &source, &report_dir).await;
    assert_eq!(
        result.status,
        JobStatus::Completed,
        "{name}: {:?}",
        result.errors
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.outputs[0]).unwrap()).unwrap();
    let inspection = &report[0]["inspection"];
    assert_eq!(inspection["format"], "Rar", "{name}");
    let mut names: Vec<String> = inspection["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            e["name"]
                .as_str()
                .unwrap()
                .trim_end_matches('/')
                .to_string()
        })
        .collect();
    names.sort();
    let mut wanted: Vec<String> = expected.iter().map(|(p, _)| p.to_string()).collect();
    wanted.sort();
    assert_eq!(names, wanted, "{name}: inspected entry names");

    let dest = temp.path().join("dest");
    let result = extract(&backend, &source, &dest).await;
    assert_eq!(
        result.status,
        JobStatus::Completed,
        "{name}: {:?}",
        result.errors
    );
    let expected: BTreeMap<String, Option<(u64, String)>> = expected
        .iter()
        .map(|(p, v)| (p.to_string(), v.map(|(s, h)| (s, h.to_string()))))
        .collect();
    assert_eq!(actual_tree(&dest), expected, "{name}: extracted tree");

    assert_eq!(
        blake3::hash(&fs::read(&source).unwrap()),
        before,
        "{name}: source changed"
    );
}

/// Extraction must fail with `needle` in the error and publish nothing.
async fn assert_rejected(name: &str, needle: &str) {
    let backend = backend();
    let source = fixture(name);
    let before = blake3::hash(&fs::read(&source).unwrap());
    let temp = tempdir().unwrap();
    let dest = temp.path().join("dest");
    let result = extract(&backend, &source, &dest).await;
    assert_eq!(
        result.status,
        JobStatus::Failed,
        "{name}: archive extracted"
    );
    let message = format!("{:?}", result.errors);
    assert!(message.contains(needle), "{name}: {message}");
    assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none());
    assert_eq!(
        blake3::hash(&fs::read(&source).unwrap()),
        before,
        "{name}: source changed"
    );
}

#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar4_compressed_extracts() {
    assert_extracts("test_read_format_rar_binary_data.rar", RAR4_COMPRESSED).await;
}

/// libarchive 3.7.2 mis-decodes this RAR4 LZSS stream (unrar verifies it); the
/// bundled bsdtar reports a CRC error and Entropy must publish nothing.
#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar4_decoder_crc_failure_fails_safe() {
    assert_rejected("test_read_format_rar_multi_lzss_blocks.rar", "bsdtar").await;
}

#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar4_directories_extract() {
    assert_extracts("test_read_format_rar_windows.rar", RAR4_STORED_DIRS).await;
}

#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar5_compressed_extracts() {
    assert_extracts("test_read_format_rar5_compressed.rar", RAR5_COMPRESSED).await;
}

#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar5_solid_extracts() {
    assert_extracts("test_read_format_rar5_solid.rar", RAR5_SOLID).await;
}

#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar4_symlink_rejected() {
    assert_rejected("test_read_format_rar.rar", "link").await;
}

#[tokio::test]
#[ignore = "requires ENTROPY_TEST_BUNDLE"]
async fn rar5_symlink_rejected() {
    assert_rejected("test_read_format_rar5_symlink.rar", "link").await;
}
