//! Bundle manifest resolution and engine path verification.
//!
//! Engines are private application dependencies rooted at the installation prefix.
//! This module reads `share/entropy/engine-manifest.json`, validates its schema,
//! asserts regular file types and safe permissions, verifies SHA-256 integrity,
//! and provides verified absolute paths.
//!
//! Engine resolution NEVER falls back to host `PATH` or system search paths.

use goblin::Object;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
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
    Jpegtran,
    LibreOffice,
    #[serde(rename = "heif-dec")]
    HeifDecoder,
    #[serde(rename = "heif-enc")]
    HeifEncoder,
    Bsdtar,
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
            Self::Jpegtran => "jpegtran",
            Self::LibreOffice => "libreoffice",
            Self::HeifDecoder => "heif-dec",
            Self::HeifEncoder => "heif-enc",
            Self::Bsdtar => "bsdtar",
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
            "jpegtran" => Some(Self::Jpegtran),
            "libreoffice" => Some(Self::LibreOffice),
            "heif-dec" => Some(Self::HeifDecoder),
            "heif-enc" => Some(Self::HeifEncoder),
            "bsdtar" => Some(Self::Bsdtar),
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
    #[serde(default)]
    pub resources: HashMap<String, LibraryEntry>,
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

struct BundleInventory<'a> {
    manifest_path: &'a Path,
    /// Basename lookup used for ELF SONAME/NEEDED resolution.
    files: HashMap<&'a std::ffi::OsStr, (&'a Path, &'a str)>,
    /// Normalized relative path lookup of every engine and library.
    by_relative: HashMap<String, (&'a Path, &'a str)>,
    /// Normalized relative paths of manifest resources.
    resource_keys: HashSet<String>,
    library_dirs: HashSet<&'a Path>,
    checked_search_dirs: std::cell::RefCell<HashSet<PathBuf>>,
}

/// Canonical manifest lookup key for a relative path: '/' separators, and
/// case-folded on Windows where the filesystem is case-insensitive.
fn manifest_key(path: &Path) -> String {
    manifest_key_with(path, cfg!(windows))
}

fn manifest_key_with(path: &Path, windows: bool) -> String {
    let key = path.to_string_lossy();
    if windows {
        key.replace('\\', "/").to_lowercase()
    } else {
        key.into_owned()
    }
}

impl<'a> BundleInventory<'a> {
    fn new(manifest: &'a EngineManifest, manifest_path: &'a Path) -> Result<Self, EngineError> {
        let mut files: HashMap<&std::ffi::OsStr, (&Path, &str)> = HashMap::new();
        let mut by_relative: HashMap<String, (&Path, &str)> = HashMap::new();
        let resource_keys: HashSet<String> = manifest
            .resources
            .keys()
            .map(|key| manifest_key(Path::new(key)))
            .collect();
        let mut library_dirs = HashSet::new();
        for (path, hash, library) in manifest
            .libraries
            .iter()
            .map(|(path, entry)| (Path::new(path), entry.sha256.as_str(), true))
            .chain(manifest.engines.values().map(|entry| {
                (
                    entry.path.as_path(),
                    entry.sha256.as_str(),
                    !entry.executable,
                )
            }))
        {
            let name = path
                .file_name()
                .ok_or_else(|| EngineError::ManifestInvalid {
                    path: manifest_path.to_path_buf(),
                    reason: format!("invalid binary path: {}", path.display()),
                })?;
            let key = manifest_key(path);
            if resource_keys.contains(&key) {
                return Err(EngineError::ManifestInvalid {
                    path: manifest_path.to_path_buf(),
                    reason: format!("binary/resource inventory overlap: {}", path.display()),
                });
            }
            if let Some((_, previous_hash)) = by_relative.insert(key, (path, hash))
                && !hash.eq_ignore_ascii_case(previous_hash)
            {
                return Err(EngineError::ManifestInvalid {
                    path: manifest_path.to_path_buf(),
                    reason: format!("conflicting manifest entries for {}", path.display()),
                });
            }
            // ELF resolves dependencies by bare SONAME, so one name with two
            // hashes is ambiguous. PE resolves per directory via `by_relative`,
            // where identical DLL names beside different engines are normal.
            if let Some((_, previous_hash)) = files.insert(name, (path, hash))
                && cfg!(unix)
                && !hash.eq_ignore_ascii_case(previous_hash)
            {
                return Err(EngineError::ManifestInvalid {
                    path: manifest_path.to_path_buf(),
                    reason: format!("ambiguous native dependency: {}", name.to_string_lossy()),
                });
            }
            if library && let Some(parent) = path.parent() {
                library_dirs.insert(parent);
            }
        }
        Ok(Self {
            manifest_path,
            files,
            by_relative,
            resource_keys,
            library_dirs,
            checked_search_dirs: std::cell::RefCell::new(HashSet::new()),
        })
    }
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

        #[cfg(windows)]
        Self::check_trusted_root(&install_root)?;
        Self::check_ancestors(&install_root)?;
        Self::check_directory(&install_root)?;
        let manifest_path = Self::checked_path(
            &install_root,
            Path::new("share/entropy/engine-manifest.json"),
            &install_root.join("share/entropy/engine-manifest.json"),
        )?;
        let metadata = fs::symlink_metadata(&manifest_path).map_err(EngineError::Io)?;
        if !metadata.is_file() {
            return Err(EngineError::NotRegularFile(manifest_path));
        }
        Self::check_permissions(&manifest_path, &metadata)?;
        if metadata.len() > 8 * 1024 * 1024 {
            return Err(EngineError::ManifestInvalid {
                path: manifest_path,
                reason: "manifest exceeds 8 MiB".into(),
            });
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
        let inventory = BundleInventory::new(&manifest, &manifest_path)?;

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
                false,
                &inventory,
            )?;
            if !entry.executable {
                verified_libraries.insert(entry.path.clone(), verified_path.clone());
            }

            verified_paths.insert(kind, verified_path);

            // Also verify companion libraries listed under this engine
            for lib_rel in &entry.libraries {
                let lib_sha = manifest
                    .libraries
                    .get(&lib_rel.to_string_lossy().into_owned())
                    .ok_or_else(|| EngineError::ManifestInvalid {
                        path: manifest_path.clone(),
                        reason: format!("missing checksum metadata for {}", lib_rel.display()),
                    })?
                    .sha256
                    .as_str();

                let verified_lib_path =
                    Self::verify_library_entry(&install_root, lib_rel, lib_sha, &inventory)?;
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
                    &lib_entry.sha256,
                    &inventory,
                )?;
                e.insert(verified_lib_path);
            }
        }

        for (relative, entry) in &manifest.resources {
            let relative_path = Path::new(relative);
            if !relative_path.starts_with("share/ghostscript")
                && !relative_path.starts_with("engines/libreoffice")
                && !relative_path.starts_with("share/entropy/fonts")
            {
                return Err(EngineError::ManifestInvalid {
                    path: manifest_path.clone(),
                    reason: format!("resource outside private runtime trees: {relative}"),
                });
            }
            if manifest.libraries.contains_key(relative)
                || manifest
                    .engines
                    .values()
                    .any(|engine| engine.path == relative_path)
            {
                return Err(EngineError::ManifestInvalid {
                    path: manifest_path.clone(),
                    reason: format!("binary/resource inventory overlap: {relative}"),
                });
            }
            Self::verify_file_entry(
                &install_root,
                Path::new(relative),
                &entry.sha256,
                false,
                true,
                &inventory,
            )?;
        }
        // Search directories must not expose unlisted files to native loaders/renderers.
        for relative in [
            "lib/engine-libraries",
            "lib/heif/plugins",
            "share/ghostscript",
            "engines/libreoffice",
            "share/entropy/fonts",
        ] {
            let directory = install_root.join(relative);
            if directory.exists() || directory.is_symlink() {
                Self::verify_directory_inventory(&install_root, &directory, &inventory)?;
            }
        }
        if verified_paths.contains_key(&EngineKind::Ghostscript)
            && (!manifest
                .resources
                .contains_key("share/ghostscript/Resource/Init/gs_init.ps")
                || !manifest
                    .resources
                    .keys()
                    .any(|p| p.starts_with("share/ghostscript/Resource/Font/"))
                || !manifest
                    .resources
                    .keys()
                    .any(|p| p.starts_with("share/ghostscript/iccprofiles/")))
        {
            return Err(EngineError::ManifestInvalid {
                path: manifest_path,
                reason: "Ghostscript requires verified initialization, fonts and ICC profiles"
                    .into(),
            });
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
        #[cfg_attr(windows, allow(unused_variables))] require_executable: bool,
        is_resource: bool,
        inventory: &BundleInventory<'_>,
    ) -> Result<PathBuf, EngineError> {
        let manifest_path = inventory.manifest_path;
        let full_path = Self::checked_path(install_root, rel_path, manifest_path)?;
        let meta = fs::symlink_metadata(&full_path).map_err(EngineError::Io)?;
        if !meta.file_type().is_file() {
            return Err(EngineError::NotRegularFile(full_path));
        }
        Self::check_permissions(&full_path, &meta)?;
        #[cfg(unix)]
        if require_executable && (meta.permissions().mode() & 0o111) == 0 {
            return Err(EngineError::NotExecutable(full_path));
        }
        if expected_sha256.len() != 64 || !expected_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(EngineError::ManifestInvalid {
                path: manifest_path.to_path_buf(),
                reason: format!("invalid SHA-256 metadata for {}", rel_path.display()),
            });
        }

        const MAX_NATIVE_FILE_BYTES: u64 = 512 * 1024 * 1024;
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(&full_path).map_err(EngineError::Io)?;
        let metadata = file.metadata().map_err(EngineError::Io)?;
        if !metadata.is_file() {
            return Err(EngineError::NotRegularFile(full_path));
        }
        Self::check_permissions(&full_path, &metadata)?;
        if metadata.len() > MAX_NATIVE_FILE_BYTES {
            return Err(EngineError::ManifestInvalid {
                path: full_path,
                reason: "native file exceeds 512 MiB".into(),
            });
        }
        let mut bytes = Vec::new();
        file.take(MAX_NATIVE_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(EngineError::Io)?;
        if bytes.len() as u64 > MAX_NATIVE_FILE_BYTES || bytes.len() as u64 != metadata.len() {
            return Err(EngineError::ManifestInvalid {
                path: full_path,
                reason: "native file changed size during verification".into(),
            });
        }
        let actual_sha256 = Sha256::digest_hex(&bytes);
        if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
            return Err(EngineError::ChecksumMismatch {
                path: full_path,
                expected: expected_sha256.to_string(),
                actual: actual_sha256,
            });
        }

        if !is_resource {
            let object = Object::parse(&bytes).map_err(|error| EngineError::ManifestInvalid {
                path: full_path.clone(),
                reason: format!("invalid native binary: {error}"),
            })?;
            let elf = match object {
                Object::Elf(elf) if cfg!(unix) => elf,
                Object::PE(pe) if cfg!(windows) => {
                    Self::verify_pe(&pe, &full_path, rel_path, inventory)?;
                    return Ok(full_path);
                }
                _ => {
                    return Err(EngineError::ManifestInvalid {
                        path: full_path,
                        reason: "processing engines and libraries must be native to this platform"
                            .into(),
                    });
                }
            };
            if !elf.is_64
                || !elf.little_endian
                || elf.header.e_machine != goblin::elf::header::EM_X86_64
                || !matches!(
                    elf.header.e_type,
                    goblin::elf::header::ET_EXEC | goblin::elf::header::ET_DYN
                )
            {
                return Err(EngineError::ManifestInvalid {
                    path: full_path,
                    reason: "native component must be an x86-64 executable/shared ELF".into(),
                });
            }
            if let Some(interpreter) = elf.interpreter {
                if !matches!(
                    interpreter,
                    "/lib64/ld-linux-x86-64.so.2" | "/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2"
                ) {
                    return Err(EngineError::ManifestInvalid {
                        path: full_path,
                        reason: format!("untrusted ELF interpreter: {interpreter}"),
                    });
                }
                let interpreter = fs::canonicalize(interpreter).map_err(EngineError::Io)?;
                Self::check_ancestors(&interpreter)?;
                let metadata = fs::metadata(&interpreter).map_err(EngineError::Io)?;
                Self::check_permissions(&interpreter, &metadata)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if metadata.uid() != 0 || !metadata.is_file() {
                        return Err(EngineError::NotRegularFile(interpreter));
                    }
                }
            }
            if let Some(soname) = elf.soname {
                let identity = inventory.files.get(std::ffi::OsStr::new(soname));
                if soname.contains('/')
                    || identity.is_none_or(|(_, hash)| !hash.eq_ignore_ascii_case(expected_sha256))
                {
                    return Err(EngineError::ManifestInvalid {
                        path: full_path,
                        reason: format!("unverified or ambiguous ELF SONAME: {soname}"),
                    });
                }
            }
            let mut search_dirs = HashSet::new();
            for path in elf.rpaths.iter().chain(&elf.runpaths) {
                for entry in path.split(':') {
                    let directory = private_loader_directory(rel_path, entry).ok_or_else(|| {
                        EngineError::ManifestInvalid {
                            path: full_path.clone(),
                            reason: format!("unconfined ELF loader path: {entry}"),
                        }
                    })?;
                    let absolute = install_root.join(&directory);
                    Self::check_directory(&absolute)?;
                    if inventory
                        .checked_search_dirs
                        .borrow_mut()
                        .insert(directory.clone())
                    {
                        Self::verify_directory_inventory(install_root, &absolute, inventory)?;
                    }
                    search_dirs.insert(directory);
                }
            }
            for needed in &elf.libraries {
                if needed.is_empty() || needed.contains('/') {
                    return Err(EngineError::ManifestInvalid {
                        path: full_path,
                        reason: format!("invalid ELF dependency: {needed}"),
                    });
                }
                if is_system_runtime(needed) {
                    continue;
                }
                let Some((target, _)) = inventory.files.get(std::ffi::OsStr::new(needed)) else {
                    return Err(EngineError::ManifestInvalid {
                        path: full_path,
                        reason: format!("unverified ELF dependency: {needed}"),
                    });
                };
                let parent = target.parent().unwrap_or_else(|| Path::new(""));
                if !search_dirs.contains(parent) && !inventory.library_dirs.contains(parent) {
                    return Err(EngineError::ManifestInvalid {
                        path: full_path,
                        reason: format!("ELF dependency is not privately reachable: {needed}"),
                    });
                }
            }
        }

        Ok(full_path)
    }

    /// Verify a library entry file.
    fn verify_library_entry(
        install_root: &Path,
        rel_path: &Path,
        expected_sha256: &str,
        inventory: &BundleInventory<'_>,
    ) -> Result<PathBuf, EngineError> {
        Self::verify_file_entry(
            install_root,
            rel_path,
            expected_sha256,
            false,
            false,
            inventory,
        )
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    fn check_permissions(path: &Path, metadata: &fs::Metadata) -> Result<(), EngineError> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(unix)]
        if metadata.permissions().mode() & 0o6022 != 0
            || (metadata.uid() != 0 && metadata.uid() != unsafe { libc::geteuid() })
        {
            return Err(EngineError::InsecurePermissions {
                path: path.to_path_buf(),
                mode: metadata.permissions().mode(),
            });
        }
        Ok(())
    }

    fn check_directory(path: &Path) -> Result<(), EngineError> {
        let metadata = fs::symlink_metadata(path).map_err(EngineError::Io)?;
        if !metadata.file_type().is_dir() {
            return Err(EngineError::NotRegularFile(path.to_path_buf()));
        }
        Self::check_permissions(path, &metadata)
    }

    fn check_ancestors(path: &Path) -> Result<(), EngineError> {
        for ancestor in path.ancestors().skip(1) {
            let metadata = fs::symlink_metadata(ancestor).map_err(EngineError::Io)?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(EngineError::NotRegularFile(ancestor.to_path_buf()));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let mode = metadata.permissions().mode();
                if (metadata.uid() != 0 && metadata.uid() != unsafe { libc::geteuid() })
                    || (mode & 0o022 != 0 && mode & 0o1000 == 0)
                    || mode & 0o6000 != 0
                {
                    return Err(EngineError::InsecurePermissions {
                        path: ancestor.to_path_buf(),
                        mode,
                    });
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                // Junctions and mount points are reparse points, not symlinks.
                if metadata.file_attributes() & 0x400 != 0 {
                    return Err(EngineError::NotRegularFile(ancestor.to_path_buf()));
                }
            }
        }
        Ok(())
    }

    /// Windows has no per-file owner/mode bits to check cheaply. Engines are
    /// trusted only inside Program Files, which standard users cannot modify.
    #[cfg(windows)]
    fn check_trusted_root(install_root: &Path) -> Result<(), EngineError> {
        let trusted = ["ProgramW6432", "ProgramFiles"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .any(|base| {
                let base = base.to_string_lossy().to_lowercase();
                let root = install_root.to_string_lossy().to_lowercase();
                root.strip_prefix(base.trim_end_matches('\\'))
                    .is_some_and(|rest| rest.starts_with('\\'))
            });
        if trusted {
            Ok(())
        } else {
            Err(EngineError::ManifestInvalid {
                path: install_root.to_path_buf(),
                reason: "Entropy must be installed under Program Files".into(),
            })
        }
    }

    /// A PE engine or DLL is x86-64 and imports only Windows system DLLs or
    /// verified DLLs from its own directory (the first place Windows loads
    /// dependencies from for an application).
    fn verify_pe(
        pe: &goblin::pe::PE<'_>,
        full_path: &Path,
        rel_path: &Path,
        inventory: &BundleInventory<'_>,
    ) -> Result<(), EngineError> {
        let invalid = |reason: String| EngineError::ManifestInvalid {
            path: full_path.to_path_buf(),
            reason,
        };
        if !pe.is_64 || pe.header.coff_header.machine != goblin::pe::header::COFF_MACHINE_X86_64 {
            return Err(invalid("native component must be an x86-64 PE".into()));
        }
        let own_dir = rel_path.parent().unwrap_or_else(|| Path::new(""));
        for import in &pe.libraries {
            if import.is_empty() || import.contains(['/', '\\']) {
                return Err(invalid(format!("invalid DLL import: {import}")));
            }
            if is_windows_system_dll(import) {
                continue;
            }
            // Resolved exactly as Windows does: beside the importer, matched
            // case-insensitively, and it must be a manifest-listed binary.
            let key = manifest_key(&own_dir.join(import));
            if !inventory.by_relative.contains_key(&key) {
                return Err(invalid(format!(
                    "unverified DLL dependency beside importer: {import}"
                )));
            }
        }
        Ok(())
    }

    fn checked_path(root: &Path, relative: &Path, manifest: &Path) -> Result<PathBuf, EngineError> {
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            || root
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(EngineError::ManifestInvalid {
                path: manifest.to_path_buf(),
                reason: format!("invalid confined path: {}", relative.display()),
            });
        }
        Self::check_directory(root)?;
        let mut path = root.to_path_buf();
        let components: Vec<_> = relative.components().collect();
        for component in &components[..components.len() - 1] {
            path.push(component.as_os_str());
            Self::check_directory(&path)?;
        }
        path.push(components.last().expect("nonempty path").as_os_str());
        Ok(path)
    }

    fn verify_directory_inventory(
        root: &Path,
        directory: &Path,
        inventory: &BundleInventory<'_>,
    ) -> Result<(), EngineError> {
        let manifest_path = inventory.manifest_path;
        Self::check_directory(directory)?;
        for entry in fs::read_dir(directory).map_err(EngineError::Io)? {
            let entry = entry.map_err(EngineError::Io)?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(EngineError::Io)?;
            if metadata.is_dir() {
                Self::verify_directory_inventory(root, &path, inventory)?;
            } else {
                let relative = path.strip_prefix(root).expect("root-confined inventory");
                let key = manifest_key(relative);
                if !metadata.is_file()
                    || (!inventory.by_relative.contains_key(&key)
                        && !inventory.resource_keys.contains(&key))
                {
                    return Err(EngineError::ManifestInvalid {
                        path: manifest_path.to_path_buf(),
                        reason: format!(
                            "unverified entry in private search directory: {}",
                            path.display()
                        ),
                    });
                }
                Self::check_permissions(&path, &metadata)?;
            }
        }
        Ok(())
    }
}

fn private_loader_directory(binary: &Path, value: &str) -> Option<PathBuf> {
    let suffix = value
        .strip_prefix("$ORIGIN")
        .or_else(|| value.strip_prefix("${ORIGIN}"))?;
    let suffix = if suffix.is_empty() {
        ""
    } else {
        suffix.strip_prefix('/')?
    };
    let mut result = binary.parent()?.to_path_buf();
    for component in Path::new(suffix).components() {
        match component {
            Component::Normal(name) => result.push(name),
            Component::CurDir => {}
            Component::ParentDir if result.pop() => {}
            _ => return None,
        }
    }
    Some(result)
}

fn is_system_runtime(name: &str) -> bool {
    name.starts_with("linux-vdso")
        || name.starts_with("linux-gate")
        || name.starts_with("ld-linux")
        || name.starts_with("ld64")
        || name.starts_with("libc.")
        || name.starts_with("libm.")
        || name.starts_with("libpthread.")
        || name.starts_with("libdl.")
        || name.starts_with("librt.")
        || name.starts_with("libresolv.")
        || name.starts_with("libutil.")
        || name.starts_with("libnsl.")
        || name.starts_with("libnss_")
        || name.starts_with("libanl.")
        || name.starts_with("libmvec.")
        || name.starts_with("libBrokenLocale.")
        || name.starts_with("libthread_db.")
}

/// DLLs that ship with every supported Windows 10/11 install and are loaded
/// from System32 (KnownDLLs or the system directory), never the bundle.
/// The Visual C++ and GCC runtimes are deliberately absent: those are bundled.
fn is_windows_system_dll(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.starts_with("api-ms-win-") || name.starts_with("ext-ms-") {
        return true;
    }
    matches!(
        name.as_str(),
        "kernel32.dll"
            | "kernelbase.dll"
            | "ntdll.dll"
            | "user32.dll"
            | "gdi32.dll"
            | "gdiplus.dll"
            | "advapi32.dll"
            | "shell32.dll"
            | "shlwapi.dll"
            | "ole32.dll"
            | "oleaut32.dll"
            | "oleacc.dll"
            | "comdlg32.dll"
            | "comctl32.dll"
            | "ws2_32.dll"
            | "wsock32.dll"
            | "mswsock.dll"
            | "msvcrt.dll"
            | "ucrtbase.dll"
            | "version.dll"
            | "winmm.dll"
            | "crypt32.dll"
            | "bcrypt.dll"
            | "bcryptprimitives.dll"
            | "ncrypt.dll"
            | "secur32.dll"
            | "sspicli.dll"
            | "setupapi.dll"
            | "cfgmgr32.dll"
            | "imm32.dll"
            | "winspool.drv"
            | "dwrite.dll"
            | "d2d1.dll"
            | "d3d9.dll"
            | "d3d11.dll"
            | "d3d12.dll"
            | "dxgi.dll"
            | "dxva2.dll"
            | "dwmapi.dll"
            | "uxtheme.dll"
            | "iphlpapi.dll"
            | "userenv.dll"
            | "rpcrt4.dll"
            | "mpr.dll"
            | "netapi32.dll"
            | "psapi.dll"
            | "dbghelp.dll"
            | "normaliz.dll"
            | "wldap32.dll"
            | "propsys.dll"
            | "usp10.dll"
            | "powrprof.dll"
            | "opengl32.dll"
            | "msimg32.dll"
            | "hid.dll"
            | "wtsapi32.dll"
            | "winhttp.dll"
            | "wininet.dll"
            | "urlmon.dll"
            | "credui.dll"
            | "shcore.dll"
            | "avrt.dll"
            | "mfplat.dll"
            | "mf.dll"
            | "mfreadwrite.dll"
            | "evr.dll"
            | "ksuser.dll"
            | "dnsapi.dll"
            | "winhttpcom.dll"
            | "wintrust.dll"
            | "msi.dll"
            | "dbgeng.dll"
            | "dcomp.dll"
            | "d3dcompiler_47.dll"
            | "windowscodecs.dll"
            | "mscms.dll"
            | "comsvcs.dll"
            | "srvcli.dll"
            | "netutils.dll"
            | "mlang.dll"
            | "esent.dll"
            | "shfolder.dll"
            | "msacm32.dll"
            | "glu32.dll"
            | "avicap32.dll"
            | "msvfw32.dll"
            | "xmllite.dll"
            | "activeds.dll"
            | "mfplay.dll"
            | "oledlg.dll"
            | "httpapi.dll"
            | "wer.dll"
            | "fontsub.dll"
    )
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

/// Private copies of real, glibc-only ELF utilities for native-boundary tests.
/// These are test inputs, never production engine discovery or fallback paths.
#[cfg(test)]
pub(crate) mod test_fixture {
    use super::*;

    pub(crate) struct NativeBundle {
        directory: tempfile::TempDir,
        pub(crate) manifest: EngineManifest,
    }

    impl NativeBundle {
        pub(crate) fn new(kind: EngineKind, source: &Path) -> Self {
            let mut fixture = Self {
                directory: crate::process::private_tempdir("entropy-native-test-").unwrap(),
                manifest: EngineManifest {
                    schema_version: 1,
                    engines: HashMap::new(),
                    libraries: HashMap::new(),
                    resources: HashMap::new(),
                },
            };
            fixture.add_engine(kind, source);
            fixture
        }

        pub(crate) fn root(&self) -> &Path {
            self.directory.path()
        }

        pub(crate) fn add_engine(&mut self, kind: EngineKind, source: &Path) {
            assert!(matches!(
                source.to_str(),
                Some("/usr/bin/true" | "/usr/bin/env" | "/usr/bin/sleep")
            ));
            let bytes = fs::read(source).expect("explicit native fixture must be installed");
            let Object::Elf(elf) = Object::parse(&bytes).unwrap() else {
                panic!("native test fixture must be a genuine ELF");
            };
            assert!(elf.libraries.iter().all(|name| is_system_runtime(name)));
            assert!(elf.rpaths.is_empty() && elf.runpaths.is_empty());
            let relative = PathBuf::from("engines").join(kind.as_str());
            self.write_file(&relative, &bytes, 0o700);
            self.manifest.engines.insert(
                kind.as_str().to_owned(),
                EngineEntry {
                    path: relative,
                    version: "native-test-input".into(),
                    sha256: Sha256::digest_hex(&bytes),
                    license: String::new(),
                    executable: true,
                    libraries: Vec::new(),
                },
            );
        }

        #[cfg_attr(not(unix), allow(unused_variables))]
        pub(crate) fn write_file(&self, relative: &Path, bytes: &[u8], mode: u32) {
            let mut directory = self.root().to_path_buf();
            for component in relative.parent().unwrap().components() {
                assert!(matches!(component, Component::Normal(_)));
                directory.push(component);
                fs::create_dir_all(&directory).unwrap();
                #[cfg(unix)]
                fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let path = self.root().join(relative);
            fs::write(&path, bytes).unwrap();
            #[cfg(unix)]
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }

        pub(crate) fn write_manifest(&self) {
            self.write_file(
                Path::new("share/entropy/engine-manifest.json"),
                &serde_json::to_vec(&self.manifest).unwrap(),
                0o600,
            );
        }

        pub(crate) fn open(&self) -> EngineBundle {
            self.write_manifest();
            EngineBundle::open(self.root()).unwrap()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixture::NativeBundle;
    use super::*;

    #[test]
    fn manifest_key_normalizes_windows_paths() {
        assert_eq!(
            manifest_key_with(Path::new(r"Engines\FFmpeg\LibStdC++-6.DLL"), true),
            "engines/ffmpeg/libstdc++-6.dll"
        );
        assert_eq!(
            manifest_key_with(Path::new("engines/ffmpeg/a.dll"), true),
            "engines/ffmpeg/a.dll"
        );
        assert_eq!(
            manifest_key_with(Path::new("Engines/A.so"), false),
            "Engines/A.so"
        );
    }
    use crate::process::private_tempdir;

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
        let temp = private_tempdir("entropy-digest-test-").unwrap();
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
        let fixture = NativeBundle::new(EngineKind::Qpdf, Path::new("/usr/bin/true"));
        let bundle = fixture.open();
        assert_eq!(
            bundle.path(EngineKind::Qpdf).unwrap(),
            fixture.root().join("engines/qpdf")
        );
        // A real host executable exists, but an absent private engine never resolves.
        assert!(Path::new("/usr/bin/true").is_file());
        assert!(matches!(
            bundle.path(EngineKind::Ffmpeg),
            Err(EngineError::EngineNotFound {
                kind: EngineKind::Ffmpeg,
                ..
            })
        ));
    }

    #[test]
    fn test_tampered_manifest_sha256_fails() {
        let mut fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/true"));
        fixture.manifest.engines.get_mut("ffmpeg").unwrap().sha256 = "0".repeat(64);
        fixture.write_manifest();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::ChecksumMismatch { path, .. })
                if path == fixture.root().join("engines/ffmpeg")
        ));
    }

    #[test]
    fn test_group_world_writable_fails() {
        let fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/true"));
        fixture.write_manifest();
        let path = fixture.root().join("engines/ffmpeg");
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::InsecurePermissions { path: rejected, .. }) if rejected == path
        ));
    }

    #[test]
    fn test_traversal_relative_path_fails() {
        let mut fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/true"));
        fixture.manifest.engines.get_mut("ffmpeg").unwrap().path = PathBuf::from("../../../bin/sh");
        fixture.write_manifest();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::ManifestInvalid { .. })
        ));
    }

    #[test]
    fn checksummed_scripts_are_not_native_engines() {
        let mut fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/true"));
        let script = b"#!/bin/sh\nexit 0\n";
        fixture.write_file(Path::new("engines/ffmpeg"), script, 0o700);
        fixture.manifest.engines.get_mut("ffmpeg").unwrap().sha256 = Sha256::digest_hex(script);
        fixture.write_manifest();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::ManifestInvalid { .. })
        ));
    }

    #[test]
    fn companion_libraries_require_checksum_inventory() {
        let mut fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/true"));
        fixture
            .manifest
            .engines
            .get_mut("ffmpeg")
            .unwrap()
            .libraries = vec![PathBuf::from("lib/engine-libraries/libunlisted.so")];
        fixture.write_manifest();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::ManifestInvalid { reason, .. })
                if reason.contains("missing checksum metadata")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn writable_and_symlinked_engine_ancestors_are_rejected() {
        let fixture = NativeBundle::new(EngineKind::Ffmpeg, Path::new("/usr/bin/true"));
        fixture.write_manifest();
        let engines = fixture.root().join("engines");
        fs::set_permissions(&engines, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::InsecurePermissions { path, .. }) if path == engines
        ));
        fs::set_permissions(&engines, fs::Permissions::from_mode(0o700)).unwrap();
        let moved = fixture.root().join("real-engines");
        fs::rename(&engines, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &engines).unwrap();
        assert!(matches!(
            EngineBundle::open(fixture.root()),
            Err(EngineError::NotRegularFile(path)) if path == engines
        ));
    }
}
