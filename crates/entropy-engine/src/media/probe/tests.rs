use super::parse_probe_json;

#[test]
fn test_parse_probe_json() {
    let json_data = br#"{
        "streams": [
            {
                "index": 0,
                "codec_name": "h264",
                "codec_type": "video",
                "width": 1280,
                "height": 720,
                "duration": "10.500"
            },
            {
                "index": 1,
                "codec_name": "aac",
                "codec_type": "audio",
                "duration": "10.500"
            }
        ],
        "format": {
            "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
            "duration": "10.500"
        }
    }"#;

    let probe = parse_probe_json(json_data).expect("valid probe json");
    assert!(probe.has_video());
    assert!(probe.has_audio());
    assert_eq!(probe.duration_seconds(), Some(10.5));
    assert_eq!(probe.container_format(), Some("mov,mp4,m4a,3gp,3g2,mj2"));
}

#[test]
fn reference_demuxers_are_flagged() {
    let probe = |name: &str| {
        parse_probe_json(
            format!(r#"{{"streams":[],"format":{{"format_name":"{name}"}}}}"#).as_bytes(),
        )
        .unwrap()
    };
    assert!(probe("concat").uses_reference_demuxer());
    assert!(probe("hls").uses_reference_demuxer());
    assert!(!probe("mov,mp4,m4a,3gp,3g2,mj2").uses_reference_demuxer());
    assert!(!probe("matroska,webm").uses_reference_demuxer());
}
