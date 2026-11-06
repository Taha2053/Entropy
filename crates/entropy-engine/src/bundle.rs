//! Bundle manifest resolution and engine path verification.
//!
//! Engines are private application dependencies rooted at the installation prefix.
//! This module reads `share/entropy/engine-manifest.json`, validates its schema,
//! asserts regular file types and safe permissions, verifies SHA-256 integrity,
//! and provides verified absolute paths.
//!
//! Engine resolution NEVER falls back to host `PATH` or system search paths.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde::{Deserialize, Serialize};

use crate::EngineError;

/// The supported private processing engines and libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineKind {
    Ffmpeg,
    Ffprobe,
    Qpdf,
    #[serde(alias = "gs")]
    Ghostscript,
    Pdfium,
}

impl EngineKind {
    /// Return the canonical manifest identifier.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Ffprobe => "ffprobe",
            Self::Qpdf => "qpdf",
            Self::Ghostscript => "ghostscript",
            Self::Pdfium => "pdfium",
        }
    }

    /// Parse from manifest key or alias.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ffmpeg" => Some(Self::Ffmpeg),
            "ffprobe" => Some(Self::Ffprobe),
            "qpdf" => Some(Self::Qpdf),
            "ghostscript" | "gs" => Some(Self::Ghostscript),
            "pdfium" | "libpdfium" => Some(Self::Pdfium),
            _ => None,
        }
    }
}

impl std::fmt::Display for EngineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Root schema of `share/entropy/engine-manifest.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineManifest {
    pub schema_version: u32,
    pub engines: HashMap<String, EngineEntry>,
    #[serde(default)]
    pub libraries: HashMap<String, LibraryEntry>,
}

/// Metadata entry for a single bundled engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineEntry {
    #[serde(alias = "relative_path")]
    pub path: PathBuf,
    pub version: String,
    pub sha256: String,
    #[serde(default)]
    pub license: String,
    #[serde(default = "default_true")]
    pub executable: bool,
    #[serde(default)]
    pub libraries: Vec<PathBuf>,
}

fn default_true() -> bool {
    true
}

/// Metadata entry for a bundled companion library.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub sha256: String,
    #[serde(default)]
    pub license: Option<String>,
}

/// Verified private engine installation bundle.
#[derive(Debug, Clone)]
pub struct EngineBundle {
    install_root: PathBuf,
    manifest: EngineManifest,
    verified_paths: HashMap<EngineKind, PathBuf>,
    verified_libraries: HashMap<PathBuf, PathBuf>,
}

impl EngineBundle {
    /// Open and verify an engine bundle at `install_root`.
    ///
    /// Reads `share/entropy/engine-manifest.json`, validates each engine and
    /// companion library, and fails closed on any tampering, permission violation,
    /// or missing file.
    pub fn open(install_root: impl AsRef<Path>) -> Result<Self, EngineError> {
        let install_root = install_root.as_ref();
        let install_root = if install_root.is_absolute() {
            install_root.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(EngineError::Io)?
                .join(install_root)
        };

        if !install_root.is_dir() {
            return Err(EngineError::ManifestNotFound(
                install_root.join("share/entropy/engine-manifest.json"),
            ));
        }

        let manifest_path = install_root.join("share/entropy/engine-manifest.json");
        if !manifest_path.exists() {
            return Err(EngineError::ManifestNotFound(manifest_path));
        }

        let manifest_content = fs::read_to_string(&manifest_path).map_err(|source| {
            EngineError::ManifestReadError {
                path: manifest_path.clone(),
                source,
            }
        })?;

        let manifest: EngineManifest =
            serde_json::from_str(&manifest_content).map_err(|source| {
                EngineError::ManifestParseError {
                    path: manifest_path.clone(),
                    source,
                }
            })?;

        if manifest.schema_version != 1 {
            return Err(EngineError::ManifestInvalid {
                path: manifest_path,
                reason: format!("unsupported schema_version: {}", manifest.schema_version),
            });
        }

        let mut verified_paths = HashMap::new();
        let mut verified_libraries = HashMap::new();

        // 1. Verify all engines
        for (name, entry) in &manifest.engines {
            let kind = EngineKind::from_name(name).ok_or_else(|| EngineError::ManifestInvalid {
                path: manifest_path.clone(),
                reason: format!("unknown engine kind '{name}' in manifest"),
            })?;

            let verified_path = Self::verify_file_entry(
                &install_root,
                &entry.path,
                &entry.sha256,
                entry.executable,
                &manifest_path,
            )?;

            verified_paths.insert(kind, verified_path);

            // Also verify companion libraries listed under this engine
            for lib_rel in &entry.libraries {
                let lib_sha = manifest
                    .libraries
                    .get(&lib_rel.to_string_lossy().into_owned())
                    .map(|l| l.sha256.as_str());

                let verified_lib_path =
                    Self::verify_library_entry(&install_root, lib_rel, lib_sha, &manifest_path)?;
                verified_libraries.insert(lib_rel.clone(), verified_lib_path);
            }
        }

        // 2. Verify all remaining top-level libraries
        for (lib_str, lib_entry) in &manifest.libraries {
            let lib_rel = PathBuf::from(lib_str);
            if let Entry::Vacant(e) = verified_libraries.entry(lib_rel) {
                let verified_lib_path = Self::verify_library_entry(
                    &install_root,
                    e.key(),
                    Some(&lib_entry.sha256),
                    &manifest_path,
                )?;
                e.insert(verified_lib_path);
            }
        }

        Ok(Self {
            install_root,
            manifest,
            verified_paths,
            verified_libraries,
        })
    }

    /// Alias for `open` adhering to architecture documentation.
    pub fn from_install_root(install_root: impl AsRef<Path>) -> Result<Self, EngineError> {
        Self::open(install_root)
    }

    /// Return the verified absolute private path for `kind`.
    ///
    /// Never queries `PATH` or host binary locations. Fails closed if the engine
    /// is not present or was not verified in the bundle.
    pub fn path(&self, kind: EngineKind) -> Result<&Path, EngineError> {
        self.verified_paths
            .get(&kind)
            .map(|p| p.as_path())
            .ok_or_else(|| EngineError::EngineNotFound {
                kind,
                path: self.install_root.clone(),
            })
    }

    /// Query the verified absolute private path for `kind`, returning `None` if missing.
    pub fn get_path(&self, kind: EngineKind) -> Option<&Path> {
        self.verified_paths.get(&kind).map(|p| p.as_path())
    }

    /// Iterate over companion libraries that passed manifest, permission, and digest checks.
    pub fn library_paths(&self) -> impl Iterator<Item = &Path> {
        self.verified_libraries.values().map(PathBuf::as_path)
    }

    /// Return the bundle installation root.
    pub fn install_root(&self) -> &Path {
        &self.install_root
    }

    /// Return the verified manifest data.
    pub fn manifest(&self) -> &EngineManifest {
        &self.manifest
    }

    /// Verify an engine entry file against security and integrity invariants.
    fn verify_file_entry(
        install_root: &Path,
        rel_path: &Path,
        expected_sha256: &str,
        require_executable: bool,
        manifest_path: &Path,
    ) -> Result<PathBuf, EngineError> {
        // Path must be relative, non-empty, and strictly Normal components (no traversal)
        if !rel_path.is_relative() {
            return Err(EngineError::ManifestInvalid {
                path: manifest_path.to_path_buf(),
                reason: format!("path must be relative: {}", rel_path.display()),
            });
        }

        for component in rel_path.components() {
            match component {
                Component::Normal(_) => {}
                _ => {
                    return Err(EngineError::ManifestInvalid {
                        path: manifest_path.to_path_buf(),
                        reason: format!("path contains invalid components: {}", rel_path.display()),
                    });
                }
            }
        }

        let full_path = install_root.join(rel_path);

        // Check file type via symlink_metadata to reject symlinks
        let meta = fs::symlink_metadata(&full_path).map_err(EngineError::Io)?;

        if !meta.file_type().is_file() {
            return Err(EngineError::NotRegularFile(full_path));
        }

        // Unix permissions: reject group/world-writable engines
        #[cfg(unix)]
        {
            let mode = meta.permissions().mode();
            if (mode & 0o022) != 0 {
                return Err(EngineError::InsecurePermissions {
                    path: full_path,
                    mode,
                });
            }

            if require_executable && (mode & 0o111) == 0 {
                return Err(EngineError::NotExecutable(full_path));
            }
        }

        // Stream the digest: bundled media engines can be hundreds of MiB.
        let actual_sha256 = Sha256::digest_file_hex(&full_path).map_err(EngineError::Io)?;
        if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
            return Err(EngineError::ChecksumMismatch {
                path: full_path,
                expected: expected_sha256.to_string(),
                actual: actual_sha256,
            });
        }

        Ok(full_path)
    }

    /// Verify a library entry file.
    fn verify_library_entry(
        install_root: &Path,
        rel_path: &Path,
        expected_sha256: Option<&str>,
        manifest_path: &Path,
    ) -> Result<PathBuf, EngineError> {
        if !rel_path.is_relative() {
            return Err(EngineError::ManifestInvalid {
                path: manifest_path.to_path_buf(),
                reason: format!("library path must be relative: {}", rel_path.display()),
            });
        }

        for component in rel_path.components() {
            match component {
                Component::Normal(_) => {}
                _ => {
                    return Err(EngineError::ManifestInvalid {
                        path: manifest_path.to_path_buf(),
                        reason: format!(
                            "library path contains invalid components: {}",
                            rel_path.display()
                        ),
                    });
                }
            }
        }

        let full_path = install_root.join(rel_path);

        let meta = fs::symlink_metadata(&full_path).map_err(EngineError::Io)?;

        if !meta.file_type().is_file() {
            return Err(EngineError::NotRegularFile(full_path));
        }

        #[cfg(unix)]
        {
            let mode = meta.permissions().mode();
            if (mode & 0o022) != 0 {
                return Err(EngineError::InsecurePermissions {
                    path: full_path,
                    mode,
                });
            }
        }

        if let Some(expected_sha) = expected_sha256 {
            let actual_sha256 = Sha256::digest_file_hex(&full_path).map_err(EngineError::Io)?;
            if !actual_sha256.eq_ignore_ascii_case(expected_sha) {
                return Err(EngineError::ChecksumMismatch {
                    path: full_path,
                    expected: expected_sha.to_string(),
                    actual: actual_sha256,
                });
            }
        }

        Ok(full_path)
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256 Hasher
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub struct Sha256 {
    state: [u32; 8],
    count: u64,
    buffer: [u8; 64],
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: H0,
            count: 0,
            buffer: [0u8; 64],
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        let buffer_idx = (self.count as usize) % 64;
        self.count = self.count.wrapping_add(data.len() as u64);

        if buffer_idx > 0 {
            let to_fill = 64 - buffer_idx;
            if data.len() >= to_fill {
                self.buffer[buffer_idx..64].copy_from_slice(&data[..to_fill]);
                Self::process_block(&mut self.state, &self.buffer);
                data = &data[to_fill..];
            } else {
                self.buffer[buffer_idx..buffer_idx + data.len()].copy_from_slice(data);
                return;
            }
        }

        while data.len() >= 64 {
            Self::process_block(&mut self.state, &data[..64]);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.count.wrapping_mul(8);
        let buffer_idx = (self.count as usize) % 64;

        self.buffer[buffer_idx] = 0x80;
        let mut pad_idx = buffer_idx + 1;

        if pad_idx > 56 {
            self.buffer[pad_idx..64].fill(0);
            Self::process_block(&mut self.state, &self.buffer);
            pad_idx = 0;
        }

        self.buffer[pad_idx..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::process_block(&mut self.state, &self.buffer);

        let mut out = [0u8; 32];
        for (i, val) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&val.to_be_bytes());
        }
        out
    }

    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut hasher = Self::new();
        hasher.update(data);
        hasher.finalize()
    }

    pub fn digest_hex(data: &[u8]) -> String {
        let hash = Self::digest(data);
        let mut s = String::with_capacity(64);
        for byte in hash {
            use std::fmt::Write;
            let _ = write!(s, "{:02x}", byte);
        }
        s
    }

    pub fn digest_file_hex(path: &Path) -> std::io::Result<String> {
        let file = fs::File::open(path)?;
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let mut buffer = [0u8; 256 * 1024];
        let mut hasher = Self::new();
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        let mut output = String::with_capacity(64);
        for byte in hasher.finalize() {
            use std::fmt::Write;
            let _ = write!(output, "{byte:02x}");
        }
        Ok(output)
    }

    fn process_block(state: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_test_executable(path: &Path, content: &[u8], mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
        #[cfg(unix)]
        {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    #[test]
    fn test_sha256_nist_vectors() {
        assert_eq!(
            Sha256::digest_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            Sha256::digest_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            Sha256::digest_hex(b"hello world"),
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );
    }

    #[test]
    fn file_digest_streams_across_buffer_boundaries() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("large-engine");
        let bytes = (0..700_000)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            Sha256::digest_file_hex(&path).unwrap(),
            Sha256::digest_hex(&bytes)
        );
    }

    #[test]
    fn test_path_fallback_impossible() {
        let temp = tempdir().unwrap();
        let root = temp.path();

        // Put a fake ffmpeg in a temporary directory and add it to PATH
        let fake_bin_dir = root.join("fake_path_bin");
        fs::create_dir_all(&fake_bin_dir).unwrap();
        let fake_ffmpeg = fake_bin_dir.join("ffmpeg");
        make_test_executable(&fake_ffmpeg, b"#!/bin/sh\necho host", 0o755);

        let old_path = std::env::var("PATH").unwrap_or_default();
        unsafe {
            std::env::set_var("PATH", format!("{}:{}", fake_bin_dir.display(), old_path));
        }

        // Create a valid bundle install_root that ONLY has qpdf, not ffmpeg
        let bundle_dir = root.join("opt_entropy");
        let manifest_dir = bundle_dir.join("share/entropy");
        fs::create_dir_all(&manifest_dir).unwrap();

        let qpdf_bin = bundle_dir.join("engines/qpdf");
        make_test_executable(&qpdf_bin, b"qpdf-test-bin", 0o755);
        let qpdf_sha = Sha256::digest_hex(b"qpdf-test-bin");

        let manifest_json = format!(
            r#"{{
                "schema_version": 1,
                "engines": {{
                    "qpdf": {{
                        "path": "engines/qpdf",
                        "version": "12.4",
                        "sha256": "{qpdf_sha}",
                        "executable": true
                    }}
                }}
            }}"#
        );
        fs::write(manifest_dir.join("engine-manifest.json"), manifest_json).unwrap();

        let bundle = EngineBundle::open(&bundle_dir).expect("bundle open should succeed");

        // qpdf succeeds and returns private path
        let qpdf_path = bundle
            .path(EngineKind::Qpdf)
            .expect("qpdf should be present");
        assert_eq!(qpdf_path, qpdf_bin);

        // ffmpeg MUST fail closed, never querying PATH
        let err = bundle.path(EngineKind::Ffmpeg).unwrap_err();
        match err {
            EngineError::EngineNotFound { kind, .. } => {
                assert_eq!(kind, EngineKind::Ffmpeg);
            }
            other => panic!("expected EngineNotFound, got {other:?}"),
        }

        // Restore PATH
        unsafe {
            std::env::set_var("PATH", old_path);
        }
    }

    #[test]
    fn test_tampered_manifest_sha256_fails() {
        let temp = tempdir().unwrap();
        let root = temp.path();

        let bin_path = root.join("engines/ffmpeg");
        make_test_executable(&bin_path, b"ffmpeg-binary-content", 0o755);

        let manifest_dir = root.join("share/entropy");
        fs::create_dir_all(&manifest_dir).unwrap();

        // Write manifest with WRONG sha256
        let manifest_json = r#"{
            "schema_version": 1,
            "engines": {
                "ffmpeg": {
                    "path": "engines/ffmpeg",
                    "version": "7.1",
                    "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                    "executable": true
                }
            }
        }"#;
        fs::write(manifest_dir.join("engine-manifest.json"), manifest_json).unwrap();

        let err = EngineBundle::open(root).unwrap_err();
        match err {
            EngineError::ChecksumMismatch { path, .. } => {
                assert_eq!(path, bin_path);
            }
            other => panic!("expected ChecksumMismatch, got {other:?}"),
        }
    }

    #[test]
    fn test_group_world_writable_fails() {
        let temp = tempdir().unwrap();
        let root = temp.path();

        let bin_path = root.join("engines/ffmpeg");
        // Mode 0o777 (world and group writable)
        make_test_executable(&bin_path, b"ffmpeg-binary-content", 0o777);
        let sha = Sha256::digest_hex(b"ffmpeg-binary-content");

        let manifest_dir = root.join("share/entropy");
        fs::create_dir_all(&manifest_dir).unwrap();

        let manifest_json = format!(
            r#"{{
                "schema_version": 1,
                "engines": {{
                    "ffmpeg": {{
                        "path": "engines/ffmpeg",
                        "version": "7.1",
                        "sha256": "{sha}",
                        "executable": true
                    }}
                }}
            }}"#
        );
        fs::write(manifest_dir.join("engine-manifest.json"), manifest_json).unwrap();

        let err = EngineBundle::open(root).unwrap_err();
        match err {
            EngineError::InsecurePermissions { path, .. } => {
                assert_eq!(path, bin_path);
            }
            other => panic!("expected InsecurePermissions, got {other:?}"),
        }
    }

    #[test]
    fn test_traversal_relative_path_fails() {
        let temp = tempdir().unwrap();
        let root = temp.path();

        let manifest_dir = root.join("share/entropy");
        fs::create_dir_all(&manifest_dir).unwrap();

        let manifest_json = r#"{
            "schema_version": 1,
            "engines": {
                "ffmpeg": {
                    "path": "../../../bin/sh",
                    "version": "7.1",
                    "sha256": "abcdef",
                    "executable": true
                }
            }
        }"#;
        fs::write(manifest_dir.join("engine-manifest.json"), manifest_json).unwrap();

        let err = EngineBundle::open(root).unwrap_err();
        match err {
            EngineError::ManifestInvalid { .. } => {}
            other => panic!("expected ManifestInvalid, got {other:?}"),
        }
    }
}
