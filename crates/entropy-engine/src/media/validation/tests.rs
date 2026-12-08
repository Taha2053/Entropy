use super::super::test_support::make_test_probe;
use super::*;

#[test]
fn test_validate_probe_stream_expectations() {
    let probe_av = make_test_probe(true, true, "mp4", Some(5.0));
    let probe_v_only = make_test_probe(true, false, "mp4", Some(5.0));
    let probe_a_only = make_test_probe(false, true, "mp3", Some(5.0));

    // Expect both video and audio
    let exp_av = ValidationExpectation {
        require_video: true,
        require_audio: true,
        ..Default::default()
    };
    assert!(validate_probe(&probe_av, &exp_av).is_ok());
    assert!(validate_probe(&probe_v_only, &exp_av).is_err());
    assert!(validate_probe(&probe_a_only, &exp_av).is_err());

    // Forbid audio (e.g. RemoveAudio or GIF)
    let exp_no_audio = ValidationExpectation {
        require_video: true,
        forbid_audio: true,
        ..Default::default()
    };
    assert!(validate_probe(&probe_v_only, &exp_no_audio).is_ok());
    assert!(validate_probe(&probe_av, &exp_no_audio).is_err());

    // Duration minimum requirement
    let exp_duration = ValidationExpectation {
        min_duration_secs: Some(4.0),
        ..Default::default()
    };
    assert!(validate_probe(&probe_av, &exp_duration).is_ok());

    let exp_duration_fail = ValidationExpectation {
        min_duration_secs: Some(10.0),
        ..Default::default()
    };
    assert!(validate_probe(&probe_av, &exp_duration_fail).is_err());
}
