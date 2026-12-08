use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, JobError, JobId, JobRequest, JobStatus, OperationOptions,
};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tempfile::tempdir;

use crate::scheduler::Backend;

use super::super::PdfBackend;
use super::super::test_support::{make_context, make_output_spec};

#[tokio::test]
async fn test_malformed_pdf_rejected() {
    let temp = tempdir().unwrap();
    let bad_pdf = temp.path().join("malformed.pdf");
    fs::write(&bad_pdf, b"THIS_IS_DEFINITELY_NOT_A_PDF_DOCUMENT").unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Inspect,
        inputs: vec![bad_pdf],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Inspect,
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);
    assert!(matches!(res.errors[0], JobError::InvalidRequest { .. }));
}

#[tokio::test]
async fn test_encrypted_pdf_rejected_with_password_required() {
    let temp = tempdir().unwrap();
    let enc_pdf = temp.path().join("encrypted.pdf");

    // Construct PDF with Encrypt dictionary in trailer
    let mut doc = Document::with_version("1.5");
    let catalog_id = (1, 0);
    let pages_id = (2, 0);
    doc.max_id = 2;

    let content_id = doc.add_object(Stream::new(
        Dictionary::new(),
        b"10 10 m 20 20 l S".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
    });

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog_dict = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    doc.objects
        .insert(catalog_id, Object::Dictionary(catalog_dict));

    let encrypt_id = doc.add_object(dictionary! {
        "Filter" => "Standard",
        "V" => 2,
        "R" => 3,
        "O" => Object::String(b"dummy_owner_key".to_vec(), lopdf::StringFormat::Literal),
        "U" => Object::String(b"dummy_user_key".to_vec(), lopdf::StringFormat::Literal),
        "P" => -4,
    });

    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Encrypt", encrypt_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).unwrap();
    fs::write(&enc_pdf, buf).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Inspect,
        inputs: vec![enc_pdf],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Inspect,
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Failed);

    // Must fail with password-required structured failure
    let err_str = res.errors[0].to_string().to_lowercase();
    assert!(err_str.contains("password required"));
    assert!(err_str.contains("encrypted"));
}
