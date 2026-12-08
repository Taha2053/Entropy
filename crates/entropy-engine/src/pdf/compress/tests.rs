use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, CompressionMode, JobError, JobId, JobRequest, JobStatus, OperationOptions,
};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tempfile::tempdir;

use crate::output::OutputValidator;
use crate::process::ProcessRunner;
use crate::scheduler::Backend;

use super::super::test_support::{create_test_pdf, make_context, make_output_spec};
use super::{EngineKind, PdfBackend, PdfOutputValidator};

fn compression_request(input: &Path, output: &Path, mode: CompressionMode) -> JobRequest {
    JobRequest {
        id: JobId::new(),
        operation: OperationId::Compress,
        inputs: vec![input.to_path_buf()],
        output: make_output_spec(output, CollisionPolicy::Fail),
        options: OperationOptions::Compress(entropy_core::jobs::CompressOptions { mode }),
    }
}

#[tokio::test]
async fn pdf_compression_refuses_nested_signed_fields_in_both_modes() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("signed.pdf");
    let mut doc = Document::load_mem(&create_test_pdf(&["Original"])).unwrap();
    let signature = doc.add_object(dictionary! {
        "Type" => "Sig",
        "ByteRange" => vec![0.into(), 40.into(), 60.into(), 10.into()],
        "Contents" => Object::string_literal("test signature"),
    });
    let signed = doc.add_object(dictionary! {
        "T" => Object::string_literal("Child"), "V" => signature,
    });
    let field = doc.add_object(dictionary! {
        "FT" => "Sig", "T" => Object::string_literal("Signatures"),
        "Kids" => vec![Object::Reference(signed)],
    });
    doc.get_dictionary_mut(signed).unwrap().set("Parent", field);
    doc.catalog_mut().unwrap().set(
        "AcroForm",
        dictionary! { "Fields" => vec![Object::Reference(field)] },
    );
    doc.save(&input).unwrap();
    let original = blake3::hash(&fs::read(&input).unwrap());
    for mode in [
        CompressionMode::Lossless,
        CompressionMode::Lossy { quality: 70 },
    ] {
        let (ctx, _rx) = make_context();
        let request = compression_request(&input, temp.path(), mode);
        let outcome = PdfBackend::without_runner().execute(request, ctx).await;
        assert_eq!(outcome.status, JobStatus::Failed);
        assert_eq!(outcome.errors, [JobError::SignedPdf]);
        assert!(outcome.outputs.is_empty());
        assert_eq!(fs::read_dir(temp.path().join("out")).unwrap().count(), 0);
        assert_eq!(blake3::hash(&fs::read(&input).unwrap()), original);
    }
}

#[tokio::test]
async fn lossy_pdf_preserves_tags_forms_and_outline_and_downsamples_nested_images() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("tagged.pdf");
    let mut doc = Document::load_mem(&create_test_pdf(&["Tagged"])).unwrap();
    let mut seed = 123u32;
    let mut deflate = ZlibEncoder::new(Vec::new(), Compression::fast());
    let mut pixels = vec![0; 900 * 600 * 3];
    for byte in &mut pixels {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        *byte = seed as u8;
    }
    deflate.write_all(&pixels).unwrap();
    let mut alpha = Stream::new(
        dictionary! {
            "Subtype" => "Image", "Width" => 900, "Height" => 600,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        pixels.into_iter().step_by(3).collect(),
    );
    alpha.compress().unwrap();
    let mask = doc.add_object(alpha);
    let raster = doc.add_object(Stream::new(
        dictionary! {
            "Subtype" => "Image", "Width" => 900, "Height" => 600,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
            "Filter" => "FlateDecode", "SMask" => mask,
        },
        deflate.finish().unwrap(),
    ));
    let image_form = doc.add_object(Stream::new(
        dictionary! {
            "Subtype" => "Form", "Resources" => dictionary! { "XObject" => dictionary! { "Photo" => raster } },
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 0.into(), 0.into()],
        },
        b"/Photo Do\n".to_vec(),
    ));
    let content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"q 72 0 0 48 0 0 cm /F Do Q\n".to_vec(),
    ));
    let page_id = doc.page_iter().next().unwrap();
    let page = doc.get_dictionary_mut(page_id).unwrap();
    page.set(
        "Resources",
        dictionary! { "XObject" => dictionary! { "F" => image_form } },
    );
    page.set("Contents", content);
    let appearance_bytes = b"0 0 72 20 re S\n";
    let appearance = doc.add_object(Stream::new(
        dictionary! { "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 72.into(), 20.into()] },
        appearance_bytes.to_vec(),
    ));
    let widget = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "P" => page_id,
        "Rect" => vec![0.into(), 0.into(), 72.into(), 20.into()],
        "AP" => dictionary! { "N" => appearance },
    });
    let value = doc.add_object(Object::string_literal("filled value"));
    let field = doc.add_object(dictionary! {
        "FT" => "Tx", "T" => Object::string_literal("Name"), "V" => value,
        "Kids" => vec![Object::Reference(widget)],
    });
    doc.get_dictionary_mut(widget).unwrap().set("Parent", field);
    doc.get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", vec![Object::Reference(widget)]);
    let unsigned = doc.add_object(dictionary! { "FT" => "Sig", "T" => Object::string_literal("Unsigned"), "V" => Object::Null });
    let tags = doc.add_object(dictionary! { "Type" => "StructTreeRoot" });
    let outline = doc.add_object(dictionary! { "Type" => "Outlines", "Count" => 0 });
    let catalog = doc.catalog_mut().unwrap();
    catalog.set("StructTreeRoot", tags);
    catalog.set("MarkInfo", dictionary! { "Marked" => true });
    catalog.set("Lang", Object::string_literal("en-US"));
    catalog.set("Outlines", outline);
    catalog.set(
        "AcroForm",
        dictionary! { "Fields" => vec![Object::Reference(field), Object::Reference(unsigned)] },
    );
    doc.save(&input).unwrap();
    let original = fs::read(&input).unwrap();
    let mut previous_size = original.len() as u64;
    for (quality, expected_width) in [(90, 600), (80, 300), (70, 200)] {
        let dir = temp.path().join(quality.to_string());
        let (ctx, _rx) = make_context();
        let request = compression_request(&input, &dir, CompressionMode::Lossy { quality });
        let outcome = PdfBackend::without_runner().execute(request, ctx).await;
        assert_eq!(outcome.status, JobStatus::Completed, "{:?}", outcome.errors);
        let path = &outcome.outputs[0];
        let size = fs::metadata(path).unwrap().len();
        assert!(size < previous_size);
        previous_size = size;
        let result = Document::load(path).unwrap();
        assert_eq!(result.page_iter().count(), 1);
        for key in [
            b"StructTreeRoot".as_slice(),
            b"MarkInfo",
            b"Lang",
            b"Outlines",
            b"AcroForm",
        ] {
            assert_eq!(
                result.catalog().unwrap().get(key).unwrap(),
                doc.catalog().unwrap().get(key).unwrap()
            );
        }
        assert_eq!(
            result.get_object(value).unwrap().as_str().unwrap(),
            b"filled value"
        );
        assert_eq!(
            result
                .get_object(appearance)
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            appearance_bytes
        );
        let image = result.get_object(raster).unwrap().as_stream().unwrap();
        assert_eq!(
            image.dict.get(b"Width").unwrap().as_i64().unwrap(),
            expected_width
        );
        assert_eq!(
            image.dict.get(b"SMask").unwrap().as_reference().unwrap(),
            mask
        );
        let mask = result.get_object(mask).unwrap().as_stream().unwrap();
        assert_eq!(
            mask.dict.get(b"Width").unwrap().as_i64().unwrap(),
            expected_width
        );
        assert_eq!(
            mask.dict.get(b"Height").unwrap(),
            image.dict.get(b"Height").unwrap()
        );
        assert_eq!(mask.filters().unwrap(), [b"FlateDecode".as_slice()]);
    }
    assert_eq!(fs::read(&input).unwrap(), original);
}

#[tokio::test]
#[ignore = "requires ENTROPY_PDF_TEST_INPUT and ENTROPY_PDF_TEST_BUNDLE"]
async fn preserving_pdf_compression_with_private_bundle() {
    let input = PathBuf::from(std::env::var_os("ENTROPY_PDF_TEST_INPUT").unwrap());
    let root = std::env::var_os("ENTROPY_PDF_TEST_BUNDLE").unwrap();
    let bundle = Arc::new(crate::EngineBundle::from_install_root(root).unwrap());
    bundle.path(EngineKind::Ghostscript).unwrap();
    bundle.path(EngineKind::Qpdf).unwrap();
    let backend = PdfBackend::new(Arc::new(ProcessRunner::new(bundle)));
    for quality in [90, 80, 70] {
        let (ctx, _rx) = make_context();
        let dir = input.parent().unwrap().join(quality.to_string());
        let request = compression_request(&input, &dir, CompressionMode::Lossy { quality });
        let outcome = backend.execute(request, ctx).await;
        assert_eq!(outcome.status, JobStatus::Completed, "{:?}", outcome.errors);
        eprintln!("{quality}: {}", outcome.outputs[0].display());
    }
}

#[tokio::test]
async fn test_lossless_compression_lopdf_fallback() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("uncompressed.pdf");
    // Uncompressed, highly repetitive content streams so lossless stream
    // compression must shrink the file.
    let long = "STREAM_TEXT ".repeat(400);
    fs::write(&pdf_path, create_test_pdf(&[long.as_str(), long.as_str()])).unwrap();

    let backend = PdfBackend::without_runner();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Compress,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Compress(entropy_core::jobs::CompressOptions {
            mode: CompressionMode::Lossless,
        }),
    };

    assert!(backend.supports(&req));
    let res = backend.execute(req, ctx).await;

    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);

    PdfOutputValidator::new()
        .with_pages(2)
        .validate(&res.outputs[0])
        .unwrap();
}

#[tokio::test]
async fn compression_that_cannot_shrink_publishes_nothing() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("tiny.pdf");
    fs::write(&pdf_path, create_test_pdf(&["A"])).unwrap();
    let out = temp.path().join("out");
    fs::create_dir(&out).unwrap();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Compress,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(&out, CollisionPolicy::Fail),
        options: OperationOptions::Compress(entropy_core::jobs::CompressOptions {
            mode: CompressionMode::Lossless,
        }),
    };
    let (ctx, _rx) = make_context();
    let before = fs::read(&pdf_path).unwrap();
    let res = PdfBackend::without_runner().execute(req, ctx).await;
    // Either it shrank (valid output) or it was reported as already compact
    // with no file written — never a same-size or larger "compressed" copy.
    if res.outputs.is_empty() {
        assert_eq!(
            res.errors,
            vec![JobError::AlreadyCompact {
                path: pdf_path.clone()
            }]
        );
        let produced: Vec<_> = walkdir::WalkDir::new(temp.path())
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file() && e.path() != pdf_path)
            .map(|e| e.path().to_path_buf())
            .collect();
        assert!(
            produced.is_empty(),
            "no file may be published: {produced:?}"
        );
    } else {
        assert!(fs::metadata(&res.outputs[0]).unwrap().len() < before.len() as u64);
    }
    assert_eq!(fs::read(&pdf_path).unwrap(), before, "source untouched");
}

#[test]
fn lossy_pdf_compression_selects_distinct_ghostscript_profiles() {
    let cases: &[(&[u8], &[&str])] = &[
        (&[90, 85], &["-dPDFSETTINGS=/printer"]),
        (&[84, 80, 75], &["-dPDFSETTINGS=/ebook"]),
        (
            &[74, 65, 1],
            &[
                "-dPDFSETTINGS=/ebook",
                "-dDownsampleColorImages=true",
                "-dColorImageResolution=100",
                "-dDownsampleGrayImages=true",
                "-dGrayImageResolution=100",
                "-dDownsampleMonoImages=true",
                "-dMonoImageResolution=300",
            ],
        ),
    ];
    for &(qualities, profile) in cases {
        let expected: Vec<_> = ["-sDEVICE=pdfwrite", "-dCompatibilityLevel=1.5"]
            .into_iter()
            .chain(profile.iter().copied())
            .chain([
                "-dDetectDuplicateImages=true",
                "-dCompressFonts=true",
                "-dNOPAUSE",
                "-dQUIET",
                "-dBATCH",
                "-sOutputFile=staging file.pdf",
                "source file.pdf",
            ])
            .map(OsString::from)
            .collect();
        for &quality in qualities {
            let spec = PdfBackend::lossy_compression_spec(
                quality,
                Path::new("source file.pdf"),
                Path::new("staging file.pdf"),
            );
            assert_eq!(spec.engine, EngineKind::Ghostscript);
            assert_eq!(spec.args, expected, "quality {quality}");
        }
    }
}

#[tokio::test]
async fn test_lossy_compression_fails_when_ghostscript_not_available() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("source.pdf");
    fs::write(&pdf_path, create_test_pdf(&["PAGE"])).unwrap();

    let backend = PdfBackend::without_runner();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Compress,
        inputs: vec![pdf_path],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Compress(entropy_core::jobs::CompressOptions {
            mode: CompressionMode::Lossy { quality: 80 },
        }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(matches!(res.errors[0], JobError::EngineNotAvailable { .. }));
}
