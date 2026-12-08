use super::*;

#[test]
fn test_matches_container_formats() {
    assert!(matches_container(
        "mov,mp4,m4a,3gp,3g2,mj2",
        ConvertFormat::Mp4
    ));
    assert!(matches_container("matroska,webm", ConvertFormat::Mkv));
    assert!(matches_container("matroska,webm", ConvertFormat::Webm));
    assert!(matches_container("mp3", ConvertFormat::Mp3));
    assert!(matches_container("wav", ConvertFormat::Wav));
    assert!(matches_container("flac", ConvertFormat::Flac));
    assert!(matches_container("ogg", ConvertFormat::Ogg));
    assert!(matches_container("opus", ConvertFormat::Opus));
    assert!(matches_container("ipod", ConvertFormat::Aac));
    assert!(matches_container("aiff", ConvertFormat::Aiff));
    assert!(matches_container("asf", ConvertFormat::Wma));
    assert!(matches_container(
        "mov,mp4,m4a,3gp,3g2,mj2",
        ConvertFormat::Mov
    ));
    assert!(matches_container("avi", ConvertFormat::Avi));
    assert!(matches_container("asf", ConvertFormat::Wmv));
    assert!(matches_container("gif", ConvertFormat::Gif));
}
