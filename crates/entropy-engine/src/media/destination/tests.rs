use entropy_core::jobs::{CollisionPolicy, OutputNaming};

use super::*;

#[test]
fn test_resolve_destination_path() {
    let input = Path::new("/dir/source.mp4");
    let spec = OutputSpec {
        location: OutputLocation::SameDirectory,
        collision: CollisionPolicy::Fail,
        naming: OutputNaming {
            prefix: "pre_".to_string(),
            suffix: "_post".to_string(),
            use_new_extension: true,
        },
    };

    let dest = resolve_destination_path(input, &spec, Some("webm")).unwrap();
    assert_eq!(dest, PathBuf::from("/dir/pre_source_post.webm"));

    let spec_keep_ext = OutputSpec {
        location: OutputLocation::Directory(PathBuf::from("/out")),
        collision: CollisionPolicy::AutoRename,
        naming: OutputNaming {
            prefix: "".to_string(),
            suffix: "_small".to_string(),
            use_new_extension: false,
        },
    };
    let dest2 = resolve_destination_path(input, &spec_keep_ext, Some("mkv")).unwrap();
    assert_eq!(dest2, PathBuf::from("/out/source_small.mp4"));
}
