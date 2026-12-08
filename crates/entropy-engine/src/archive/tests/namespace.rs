use super::super::validate_entry_path;

#[test]
fn test_validate_entry_path_invariants() {
    // Valid normal paths
    assert!(validate_entry_path("file.txt").is_ok());
    assert!(validate_entry_path("dir/subdir/file.png").is_ok());

    // Relative path traversal (..)
    assert!(validate_entry_path("../../etc/passwd").is_err());
    assert!(validate_entry_path("a/b/../../c").is_err());
    assert!(validate_entry_path("../secret").is_err());

    // Absolute paths
    assert!(validate_entry_path("/etc/shadow").is_err());
    assert!(validate_entry_path("/root/.bashrc").is_err());

    // Windows drive and backslash
    assert!(validate_entry_path("C:\\Windows\\System32").is_err());
    assert!(validate_entry_path("sub\\file.txt").is_err());
    assert!(validate_entry_path("file.txt:stream").is_err());

    // NUL byte
    assert!(validate_entry_path("file\0.txt").is_err());

    // Windows reserved devices
    assert!(validate_entry_path("con.txt").is_err());
    assert!(validate_entry_path("NUL").is_err());
    assert!(validate_entry_path("dir/AUX.dat").is_err());
    assert!(validate_entry_path("COM1").is_err());
}
