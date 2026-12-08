use lopdf::Document;

use super::super::test_support::create_test_pdf;
use super::{LossyRoute, lossy_route};

#[test]
fn plain_pdf_routes_to_ghostscript() {
    let doc = Document::load_mem(&create_test_pdf(&["Plain"])).unwrap();
    assert_eq!(lossy_route(&doc).unwrap(), LossyRoute::Ghostscript);
}
