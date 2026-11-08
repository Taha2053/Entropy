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
        data_dir.join("icons/io.entropy.Entropy.svg").display()
    );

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
