use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ExtractPagesOptions, JobError, JobId, JobRequest, JobStatus, OperationOptions,
    PageRange, RotateAngle, RotateOptions, SplitOptions,
};
use lopdf::Document;
use tempfile::tempdir;

use crate::output::OutputValidator;
use crate::scheduler::Backend;

use super::super::test_support::{create_test_pdf, make_context, make_output_spec};
use super::{PdfBackend, PdfOutputValidator};

#[tokio::test]
async fn test_merge_page_order_and_count() {
    let temp = tempdir().unwrap();
    let pdf1_path = temp.path().join("doc1.pdf");
    let pdf2_path = temp.path().join("doc2.pdf");

    fs::write(&pdf1_path, create_test_pdf(&["ALPHA_1", "ALPHA_2"])).unwrap();
    fs::write(&pdf2_path, create_test_pdf(&["BETA_1", "BETA_2", "BETA_3"])).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Merge,
        inputs: vec![pdf1_path.clone(), pdf2_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Merge,
    };

    assert!(backend.supports(&req));
    let res = backend.execute(req, ctx).await;

    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);
    assert!(res.errors.is_empty());

    let merged_file = &res.outputs[0];
    assert!(merged_file.exists());

    // Verify reopened file with PdfOutputValidator
    let validator = PdfOutputValidator::new()
        .with_pages(5)
        .with_text_markers(vec!["ALPHA_1", "ALPHA_2", "BETA_1", "BETA_2", "BETA_3"]);
    validator.validate(merged_file).unwrap();

    // Verify vector content was preserved without rasterization
    let doc = Document::load(merged_file).unwrap();
    let content_bytes = doc.get_page_content(doc.get_pages()[&1]);
    let content_str = String::from_utf8_lossy(&content_bytes);
    assert!(content_str.contains("100 100 200 200 re S"));

    // Verify originals remain untouched
    assert!(pdf1_path.exists());
    assert!(pdf2_path.exists());
}

#[tokio::test]
async fn test_split_ranges_and_count() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("source.pdf");
    fs::write(
        &pdf_path,
        create_test_pdf(&["PAGE_1", "PAGE_2", "PAGE_3", "PAGE_4"]),
    )
    .unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Split,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Split(SplitOptions {
            ranges: vec![
                PageRange { start: 1, end: 2 },
                PageRange { start: 3, end: 4 },
            ],
        }),
    };

    assert!(backend.supports(&req));
    let res = backend.execute(req, ctx).await;

    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 2);
    assert!(res.errors.is_empty());

    // Validate part 1
    PdfOutputValidator::new()
        .with_pages(2)
        .with_text_markers(vec!["PAGE_1", "PAGE_2"])
        .validate(&res.outputs[0])
        .unwrap();

    // Validate part 2
    PdfOutputValidator::new()
        .with_pages(2)
        .with_text_markers(vec!["PAGE_3", "PAGE_4"])
        .validate(&res.outputs[1])
        .unwrap();
}

#[tokio::test]
async fn test_split_invalid_ranges_rejected() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("source.pdf");
    fs::write(&pdf_path, create_test_pdf(&["P1", "P2"])).unwrap();

    let backend = PdfBackend::default();

    // 1. Zero start page
    let (ctx, _rx) = make_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Split,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Split(SplitOptions {
            ranges: vec![PageRange { start: 0, end: 1 }],
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));

    // 2. Start > end
    let (ctx, _rx) = make_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Split,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Split(SplitOptions {
            ranges: vec![PageRange { start: 2, end: 1 }],
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));

    // 3. Out of bounds end > total_pages
    let (ctx, _rx) = make_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Split,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Split(SplitOptions {
            ranges: vec![PageRange { start: 1, end: 5 }],
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));
}

#[tokio::test]
async fn test_extract_pages_order_and_count() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("source.pdf");
    fs::write(&pdf_path, create_test_pdf(&["ALPHA", "BETA", "GAMMA"])).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    // Extract pages in reverse order: [3, 1]
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractPages,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::ExtractPages(ExtractPagesOptions { pages: vec![3, 1] }),
    };

    assert!(backend.supports(&req));
    let res = backend.execute(req, ctx).await;

    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);

    // Verify reopened output has 2 pages in exact [GAMMA, ALPHA] order
    PdfOutputValidator::new()
        .with_pages(2)
        .with_text_markers(vec!["GAMMA", "ALPHA"])
        .validate(&res.outputs[0])
        .unwrap();
}

#[tokio::test]
async fn test_extract_pages_out_of_bounds_rejected() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("source.pdf");
    fs::write(&pdf_path, create_test_pdf(&["P1", "P2"])).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::ExtractPages,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::ExtractPages(ExtractPagesOptions { pages: vec![1, 5] }),
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));
}

#[tokio::test]
async fn test_rotate_orientation_and_reopen() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("source.pdf");
    fs::write(&pdf_path, create_test_pdf(&["ROTATE_ME"])).unwrap();

    let backend = PdfBackend::default();

    // Test Cw90
    let (ctx, _rx) = make_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Cw90,
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    PdfOutputValidator::new()
        .with_pages(1)
        .with_rotation(90)
        .validate(&res.outputs[0])
        .unwrap();

    // Test Rotate180
    let (ctx, _rx) = make_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::AutoRename),
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Rotate180,
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    PdfOutputValidator::new()
        .with_pages(1)
        .with_rotation(180)
        .validate(&res.outputs[0])
        .unwrap();

    // Test Ccw90 (270 degrees)
    let (ctx, _rx) = make_context();
    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Rotate,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::AutoRename),
        options: OperationOptions::Rotate(RotateOptions {
            angle: RotateAngle::Ccw90,
        }),
    };
    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    PdfOutputValidator::new()
        .with_pages(1)
        .with_rotation(270)
        .validate(&res.outputs[0])
        .unwrap();
}
