use std::fs;

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{CollisionPolicy, JobId, JobRequest, JobStatus, OperationOptions};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tempfile::tempdir;

use crate::output::OutputValidator;
use crate::scheduler::Backend;

use super::super::test_support::{create_test_pdf, make_context, make_output_spec};
use super::{PdfBackend, PdfOutputValidator, edit_metadata_doc, read_pdf_metadata};

#[tokio::test]
async fn test_remove_metadata_strips_info_and_metadata() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("with_meta.pdf");

    // Construct PDF with Info dictionary and Metadata stream
    let mut doc = Document::with_version("1.5");
    let catalog_id = (1, 0);
    let pages_id = (2, 0);
    doc.max_id = 2;

    let info_id = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Secret Title"),
        "Author" => Object::string_literal("Author X"),
        "Subject" => Object::string_literal("Confidential Subject"),
    });

    let xmp_stream = Stream::new(
        Dictionary::new(),
        b"<x:xmpmeta>Confidential Metadata</x:xmpmeta>".to_vec(),
    );
    let xmp_id = doc.add_object(xmp_stream);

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
        "Metadata" => xmp_id,
    };
    doc.objects
        .insert(catalog_id, Object::Dictionary(catalog_dict));
    doc.trailer.set("Info", info_id);
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).unwrap();
    fs::write(&pdf_path, buf).unwrap();

    // Verify metadata was present
    let loaded = Document::load(&pdf_path).unwrap();
    assert!(loaded.trailer.has(b"Info"));

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::RemoveMetadata,
        inputs: vec![pdf_path.clone()],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::RemoveMetadata,
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);

    // Validate with PdfOutputValidator
    PdfOutputValidator::new()
        .with_pages(1)
        .with_info_absent(true)
        .validate(&res.outputs[0])
        .unwrap();

    // Also check directly on Document
    let cleaned = Document::load(&res.outputs[0]).unwrap();
    assert!(!cleaned.trailer.has(b"Info"));
    let catalog = cleaned.catalog().unwrap();
    assert!(!catalog.has(b"Metadata"));
}

#[tokio::test]
async fn test_inspect_pdf_publishes_json_report() {
    let temp = tempdir().unwrap();
    let pdf_path = temp.path().join("doc.pdf");
    fs::write(&pdf_path, create_test_pdf(&["P1", "P2", "P3"])).unwrap();

    let backend = PdfBackend::default();
    let (ctx, _rx) = make_context();

    let req = JobRequest {
        id: JobId::new(),
        operation: OperationId::Inspect,
        inputs: vec![pdf_path],
        output: make_output_spec(temp.path(), CollisionPolicy::Fail),
        options: OperationOptions::Inspect,
    };

    let res = backend.execute(req, ctx).await;
    assert_eq!(res.status, JobStatus::Completed);
    assert_eq!(res.outputs.len(), 1);
    assert_eq!(res.size_delta, None);
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(&res.outputs[0]).unwrap()).unwrap();
    assert_eq!(report[0]["page_count"], 3);
    assert_eq!(report[0]["pages"].as_array().unwrap().len(), 3);
    assert!(report[0]["pages"][0]["width_pt"].as_f64().unwrap() > 0.0);
}

#[test]
fn edit_metadata_sets_unicode_and_clears_fields() {
    let mut doc = lopdf::Document::load_mem(&create_test_pdf(&["A", "B"])).unwrap();
    edit_metadata_doc(
        &mut doc,
        &entropy_core::jobs::MetadataFields {
            title: Some("Rapport été".into()),
            author: Some("Taha".into()),
            ..Default::default()
        },
    );
    let dir = tempdir().unwrap();
    let path = dir.path().join("out.pdf");
    doc.save(&path).unwrap();
    let read = read_pdf_metadata(&path);
    assert_eq!(read.title.as_deref(), Some("Rapport été"));
    assert_eq!(read.author.as_deref(), Some("Taha"));

    let mut doc = lopdf::Document::load(&path).unwrap();
    edit_metadata_doc(
        &mut doc,
        &entropy_core::jobs::MetadataFields {
            title: Some(String::new()),
            ..Default::default()
        },
    );
    doc.save(&path).unwrap();
    let read = read_pdf_metadata(&path);
    assert_eq!(read.title, None, "empty value removes the field");
    assert_eq!(read.author.as_deref(), Some("Taha"), "untouched field kept");
    assert_eq!(lopdf::Document::load(&path).unwrap().get_pages().len(), 2);
}
