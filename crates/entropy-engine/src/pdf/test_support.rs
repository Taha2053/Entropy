use std::fs;
use std::path::Path;

use entropy_core::jobs::{CollisionPolicy, JobProgress, OutputLocation, OutputNaming, OutputSpec};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::scheduler::JobContext;

/// Helper to create a minimal valid PDF with distinct text markers and vector operations.
pub(super) fn create_test_pdf(markers: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let catalog_id = (1, 0);
    let pages_id = (2, 0);
    doc.max_id = 2;

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
    });

    let mut page_refs = Vec::new();

    for marker in markers {
        // Include both vector rectangle path and text operator
        let content_str = format!("BT /F1 12 Tf 72 700 Td ({marker}) Tj ET 100 100 200 200 re S\n");
        let content_stream = Stream::new(Dictionary::new(), content_str.into_bytes());
        let content_id = doc.add_object(content_stream);

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => resources_id,
        });

        page_refs.push(Object::Reference(page_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_refs.clone(),
        "Count" => page_refs.len() as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog_dict = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    doc.objects
        .insert(catalog_id, Object::Dictionary(catalog_dict));
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).unwrap();
    buf
}

/// Helper to create an output spec pointing to `dir`.
pub(super) fn make_output_spec(dir: &Path, policy: CollisionPolicy) -> OutputSpec {
    let out_dir = dir.join("out");
    let _ = fs::create_dir_all(&out_dir);
    OutputSpec {
        location: OutputLocation::Directory(out_dir),
        collision: policy,
        naming: OutputNaming::default(),
    }
}

/// Helper to create a dummy job context.
pub(super) fn make_context() -> (JobContext, mpsc::Receiver<JobProgress>) {
    let (tx, rx) = mpsc::channel(64);
    (JobContext::new(CancellationToken::new(), tx), rx)
}
