use std::fs;
use std::sync::Arc;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, ConvertOptions, JobId, JobRequest, JobStatus, OperationOptions,
    OutputLocation, OutputNaming, OutputSpec,
};
use lopdf::{Document, Object};
use tempfile::tempdir;

use crate::output::OutputValidator;
use crate::scheduler::Backend;

use super::super::parse_pdf_bounded;
use super::super::test_support::{create_test_pdf, make_context, make_output_spec};
use super::{EngineKind, PdfBackend, PdfOutputValidator, ProcessRunner, format_to_extension};

#[tokio::test]
async fn test_images_to_pdf_conversion() {
    let temp = tempdir().unwrap();
    let img1_path = temp.path().join("img1.png");
    let img2_path = temp.path().join("img2.png");

    // Create two 16x16 PNG images
    let img1 = image::RgbImage::new(16, 16);
    let img2 = image::RgbImage::new(32, 24);
    img1.save(&img1_path).unwrap();
    img2.save(&img2_path).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![img1_path.clone(), img2_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Pdf,
            quality: None,
        }),
    };

    assert!(backend.supports(&req));
    let res = backend.execute(req, ctx).await;

    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);

    // Validate produced PDF has 2 pages
    PdfOutputValidator::new()
        .with_pages(2)
        .validate(&res.outputs[0])
        .unwrap();

    // Verify dimensions of both pages match images
    let doc = Document::load(&res.outputs[0]).unwrap();
    let pages = doc.get_pages();
    let p1_dict = doc.get_dictionary(pages[&1]).unwrap();
    let p1_mb = p1_dict.get(b"MediaBox").and_then(Object::as_array).unwrap();
    assert_eq!(p1_mb[2].as_i64().unwrap(), 16);
    assert_eq!(p1_mb[3].as_i64().unwrap(), 16);

    let p2_dict = doc.get_dictionary(pages[&2]).unwrap();
    let p2_mb = p2_dict.get(b"MediaBox").and_then(Object::as_array).unwrap();
    assert_eq!(p2_mb[2].as_i64().unwrap(), 32);
    assert_eq!(p2_mb[3].as_i64().unwrap(), 24);
}
#[tokio::test]
async fn test_images_to_pdf_conversion_with_svg() {
    let temp = tempdir().unwrap();
    let svg_path = temp.path().join("drawing.svg");
    let svg_data = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
        <rect width="40" height="40" fill="#3157D5"/>
    </svg>"##;
    fs::write(&svg_path, svg_data).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![svg_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Pdf,
            quality: None,
        }),
    };

    assert!(backend.supports(&req));
    let res = backend.execute(req, ctx).await;

    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);

    PdfOutputValidator::new()
        .with_pages(1)
        .validate(&res.outputs[0])
        .unwrap();
}

#[test]
fn pdf_text_escapes_formula_cells_only_in_delimited_tables() {
    let pages =
        ["=SUM(1,2)\n+1\n-2\n@name\n\tstart\n\rfirst\n =\"a\"\nplain\n1+2\n'already".into()];
    let expected = concat!(
        "\"'=SUM(1,2)\"\r\n\"'+1\"\r\n\"'-2\"\r\n\"'@name\"\r\n",
        "\"'\tstart\"\r\n\"'\rfirst\"\r\n\"' =\"\"a\"\"\"\r\n",
        "plain\r\n1+2\r\n'already\r\n"
    );
    for format in [ConvertFormat::Csv, ConvertFormat::Tsv] {
        assert_eq!(
            super::export_pdf_text_table(&pages, format).unwrap(),
            expected.as_bytes()
        );
    }
    let ods = super::export_pdf_text_table(&pages, ConvertFormat::Ods).unwrap();
    let workbook = crate::spreadsheet_backend::parse_ods(&ods).unwrap();
    assert_eq!(
        workbook.sheets[0].cells[&(0, 0)],
        crate::spreadsheet_backend::CellValue::String("=SUM(1,2)".into())
    );
}

#[tokio::test]
async fn test_convert_pdf_to_document_formats() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("report.pdf");
    fs::write(
        &pdf_path,
        create_test_pdf(&[
            "Page 1 Introduction",
            "Page 2 Financial Data",
            "Page 3 Conclusion",
        ]),
    )
    .unwrap();

    let backend = PdfBackend::default();

    for (fmt, ext) in [
        (ConvertFormat::Txt, "txt"),
        (ConvertFormat::Md, "md"),
        (ConvertFormat::Html, "html"),
        (ConvertFormat::Ods, "ods"),
        (ConvertFormat::Csv, "csv"),
        (ConvertFormat::Tsv, "tsv"),
        (ConvertFormat::Xlsx, "xlsx"),
        (ConvertFormat::Epub, "epub"),
        (ConvertFormat::Pages, "pages"),
    ] {
        let (ctx, _rx) = make_context();
        let out_dir = temp.path().join(format!("out_{ext}"));
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![pdf_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: fmt,
                quality: None,
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;
        assert_eq!(
            res.status,
            JobStatus::Completed,
            "Failed converting to {ext}"
        );
        assert_eq!(res.outputs.len(), 1);
        let out_file = &res.outputs[0];
        assert!(out_file.exists());
        assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

        let content = fs::read(out_file).unwrap();
        assert!(!content.is_empty(), "Output file for {ext} is empty");

        if fmt == ConvertFormat::Txt {
            let text = String::from_utf8(content).unwrap();
            assert!(text.contains("Page 1 Introduction"));
            assert!(text.contains("Page 2 Financial Data"));
        } else if fmt == ConvertFormat::Md {
            let md = String::from_utf8(content).unwrap();
            assert!(md.contains("# Page 1"));
            assert!(md.contains("Page 1 Introduction"));
            assert!(md.contains("# Page 2"));
        } else if matches!(
            fmt,
            ConvertFormat::Html | ConvertFormat::Csv | ConvertFormat::Tsv
        ) {
            let text = String::from_utf8(content).unwrap();
            assert!(text.contains("Page 1 Introduction"));
            assert!(text.contains("Page 3 Conclusion"));
        } else {
            // Office documents are tested separately with a real private engine.
            let reader = std::io::Cursor::new(content);
            let zip = zip::read::ZipArchive::new(reader).unwrap();
            assert!(!zip.is_empty());
        }
    }
}

#[tokio::test]
async fn native_pdf_exports_fail_closed_without_private_engine() {
    let temporary = tempdir().unwrap();
    let input = temporary.path().join("source.pdf");
    let original = create_test_pdf(&["PRIVATE ENGINE REQUIRED"]);
    fs::write(&input, &original).unwrap();
    let backend = PdfBackend::default();
    for format in [ConvertFormat::Pptx, ConvertFormat::Docx] {
        let request = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![input.clone()],
            output: make_output_spec(temporary.path(), CollisionPolicy::Fail),
            options: OperationOptions::Convert(ConvertOptions {
                format,
                quality: None,
            }),
        };
        assert!(!backend.supports(&request));
        let (context, _receiver) = make_context();
        let result = backend.execute(request, context).await;
        assert_eq!(result.status, JobStatus::Failed);
        assert!(result.outputs.is_empty());
    }
    assert_eq!(fs::read(input).unwrap(), original);
}

#[tokio::test]
#[ignore = "requires ENTROPY_OFFICE_TEST_BUNDLE with verified LibreOffice and Ghostscript"]
async fn native_pdf_pptx_round_trip_retains_every_page_text_graphics_and_geometry() {
    let root = std::env::var_os("ENTROPY_OFFICE_TEST_BUNDLE")
        .expect("set ENTROPY_OFFICE_TEST_BUNDLE to a verified private bundle root");
    let bundle = Arc::new(crate::EngineBundle::from_install_root(root).unwrap());
    bundle.path(EngineKind::LibreOffice).unwrap();
    bundle.path(EngineKind::Ghostscript).unwrap();
    let runner = Arc::new(ProcessRunner::new(bundle));
    let temporary = tempdir().unwrap();
    let input = temporary.path().join("source.pdf");
    let original = create_test_pdf(&["FIRST PAGE", "MIDDLE PAGE", "LAST PAGE"]);
    fs::write(&input, &original).unwrap();
    let backend = PdfBackend::new(runner.clone());
    let request = JobRequest {
        id: JobId::new(),
        operation: OperationId::Convert,
        inputs: vec![input.clone()],
        output: make_output_spec(temporary.path(), CollisionPolicy::Fail),
        options: OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Pptx,
            quality: None,
        }),
    };
    let (context, _receiver) = make_context();
    let result = backend.execute(request, context).await;
    assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
    assert_eq!(result.outputs.len(), 1);
    let presentation = result.outputs[0].clone();
    let slides = crate::slide_backend::SlideBackend::new_with_runner(runner);
    for format in [ConvertFormat::Pdf, ConvertFormat::Png, ConvertFormat::Jpeg] {
        let output = temporary
            .path()
            .join(format!("roundtrip_{}", format_to_extension(format)));
        fs::create_dir(&output).unwrap();
        let request = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![presentation.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(output),
                naming: OutputNaming::default(),
                collision: CollisionPolicy::Fail,
            },
            options: OperationOptions::Convert(ConvertOptions {
                format,
                quality: Some(95),
            }),
        };
        let (context, _receiver) = make_context();
        let result = slides.execute(request, context).await;
        assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
        if format == ConvertFormat::Pdf {
            assert_eq!(result.outputs.len(), 1);
            let document = parse_pdf_bounded(&result.outputs[0], None).unwrap();
            assert_eq!(document.get_pages().len(), 3);
            for (page, marker) in [(1, "FIRST PAGE"), (2, "MIDDLE PAGE"), (3, "LAST PAGE")] {
                assert!(document.extract_text(&[page]).unwrap().contains(marker));
            }
        } else {
            assert_eq!(result.outputs.len(), 3);
            for image in result.outputs {
                let decoded = image::open(image).unwrap().to_rgb8();
                assert_eq!(decoded.dimensions(), (2550, 3300));
                // The rectangle lies far below text: this cannot pass on a
                // text-only presentation or an empty graphic placeholder.
                assert!((2050..2900).any(|y| (410..425).any(|x| {
                    decoded
                        .get_pixel(x, y)
                        .0
                        .iter()
                        .all(|channel| *channel < 100)
                })));
            }
        }
    }
    assert_eq!(fs::read(input).unwrap(), original);
}
