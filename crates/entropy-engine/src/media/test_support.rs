use super::probe::{FfprobeOutput, FormatInfo, StreamInfo};

pub(super) fn make_test_probe(
    has_v: bool,
    has_a: bool,
    container: &str,
    duration_sec: Option<f64>,
) -> FfprobeOutput {
    let mut streams = Vec::new();
    if has_v {
        streams.push(StreamInfo {
            index: 0,
            codec_name: Some("h264".to_string()),
            codec_type: Some("video".to_string()),
            width: Some(1920),
            height: Some(1080),
            duration: duration_sec.map(|d| d.to_string()),
            ..Default::default()
        });
    }
    if has_a {
        streams.push(StreamInfo {
            index: if has_v { 1 } else { 0 },
            codec_name: Some("aac".to_string()),
            codec_type: Some("audio".to_string()),
            duration: duration_sec.map(|d| d.to_string()),
            channels: Some(2),
            sample_rate: Some("48000".to_string()),
            ..Default::default()
        });
    }

    let format = Some(FormatInfo {
        format_name: Some(container.to_string()),
        duration: duration_sec.map(|d| d.to_string()),
        ..Default::default()
    });

    FfprobeOutput { streams, format }
}
