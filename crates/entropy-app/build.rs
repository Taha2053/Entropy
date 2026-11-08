use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let data_dir = manifest_dir.join("../../data");
    let manifest = data_dir.join("entropy.gresource.xml");
    let target = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("entropy.gresource");

    println!("cargo:rerun-if-changed={}", manifest.display());
    println!(
        "cargo:rerun-if-changed={}",
        data_dir.join("icons/wheel").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        data_dir.join("icons/ui").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        data_dir.join("icons/format").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        data_dir.join("icons/io.entropy.Entropy.svg").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        data_dir.join("sounds").display()
    );

    let git_commit = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "release".to_string());
    println!("cargo:rustc-env=ENTROPY_BUILD_COMMIT={}", git_commit);
    let status = Command::new("glib-compile-resources")
        .arg("--target")
        .arg(&target)
        .arg("--sourcedir")
        .arg(&data_dir)
        .arg(&manifest)
        .status()
        .expect("glib-compile-resources is required to build Entropy icon resources");

    assert!(status.success(), "glib-compile-resources failed");
}
