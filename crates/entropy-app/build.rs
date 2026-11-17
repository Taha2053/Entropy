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
    // Re-stamp the commit whenever HEAD moves (checkout, commit, merge).
    let git_dir = Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|path| path.is_dir());
    if let Some(git_dir) = git_dir {
        println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
        println!(
            "cargo:rerun-if-changed={}",
            git_dir.join("refs/heads").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            git_dir.join("packed-refs").display()
        );
    }
    let status = Command::new("glib-compile-resources")
        .arg("--target")
        .arg(&target)
        .arg("--sourcedir")
        .arg(&data_dir)
        .arg(&manifest)
        .status()
        .expect("glib-compile-resources is required to build Entropy icon resources");

    assert!(status.success(), "glib-compile-resources failed");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        compile_windows_resources(&manifest_dir);
    }
}

fn compile_windows_resources(manifest_dir: &std::path::Path) {
    let win_dir = manifest_dir.join("../../packaging/windows");
    let rc = win_dir.join("entropy.rc");
    for file in ["entropy.rc", "entropy.ico", "entropy.exe.manifest"] {
        println!("cargo:rerun-if-changed={}", win_dir.join(file).display());
    }
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=WINDRES");

    let tool = ["RC", "WINDRES"]
        .iter()
        .find_map(|name| env::var_os(name).filter(|v| !v.is_empty()))
        .or_else(|| {
            ["llvm-windres", "x86_64-w64-mingw32-windres"]
                .iter()
                .find(|name| Command::new(name).arg("--version").output().is_ok())
                .map(Into::into)
        })
        .expect("llvm-windres is required to build Entropy Windows resources (set RC or WINDRES)");

    let version = |key: &str| env::var(key).unwrap_or_else(|_| panic!("{key} not set"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    // windres' preprocessor mangles quoted -D values, so pass versions via a header.
    std::fs::write(
        out_dir.join("entropy-version.h"),
        format!(
            "#define ENTROPY_VER_MAJOR {}\n#define ENTROPY_VER_MINOR {}\n#define ENTROPY_VER_PATCH {}\n#define ENTROPY_VERSION_STR \"{}\"\n",
            version("CARGO_PKG_VERSION_MAJOR"),
            version("CARGO_PKG_VERSION_MINOR"),
            version("CARGO_PKG_VERSION_PATCH"),
            version("CARGO_PKG_VERSION"),
        ),
    )
    .expect("write entropy-version.h");
    let obj = out_dir.join("entropy-res.o");
    let status = Command::new(&tool)
        .arg("--target=pe-x86-64")
        .arg("-I")
        .arg(&win_dir)
        .arg("-I")
        .arg(&out_dir)
        .arg("-i")
        .arg(&rc)
        .arg("-o")
        .arg(&obj)
        .arg("-O")
        .arg("coff")
        .status()
        .expect("failed to run windres");
    assert!(status.success(), "windres failed");
    println!("cargo:rustc-link-arg-bins={}", obj.display());
}
