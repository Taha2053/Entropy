//! Bounds are enforced before handing TAR metadata or ZIP directories to parsers.
use super::{ArchiveError, ArchiveLimits, enforce_inspection_limits, validate_entry_path};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::path::Component;
use std::path::{Path, PathBuf};
use tar::Header;
use tokio_util::sync::CancellationToken;

pub(super) const METADATA_LIMIT: u64 = 16 * 1024 * 1024;
const HEADER_LIMIT: u64 = 64 * 1024;

pub(super) fn cancelled(token: Option<&CancellationToken>) -> Result<(), ArchiveError> {
    if token.is_some_and(CancellationToken::is_cancelled) {
        return Err(ArchiveError::Cancelled);
    }
    Ok(())
}

pub(super) fn stream_limit(limits: &ArchiveLimits) -> u64 {
    limits
        .max_total_bytes
        .saturating_add(METADATA_LIMIT)
        .saturating_add(limits.max_files.saturating_mul(1024))
        .saturating_add(1024 * 1024)
}

/// Resolve a user-selected path's ancestors once; the final component is kept
/// verbatim so `open_source` still refuses it when it is a symlink.
pub(super) fn canonical_parent(path: &Path) -> Result<PathBuf, ArchiveError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let name = absolute.file_name().ok_or_else(|| {
        ArchiveError::Security(format!(
            "Path has no final component: {}",
            absolute.display()
        ))
    })?;
    let parent = absolute.parent().ok_or_else(|| {
        ArchiveError::Security(format!("Path has no parent: {}", absolute.display()))
    })?;
    Ok(std::fs::canonicalize(parent)?.join(name))
}

/// Traverse from an already-open directory, rejecting symlinks in every component.
/// Callers pass paths from `canonical_parent` or descendants discovered beneath one.
#[cfg(unix)]
pub(super) fn open_source(path: &Path) -> Result<File, ArchiveError> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")?;
    let components: Vec<_> = absolute
        .components()
        .filter(|c| !matches!(c, Component::RootDir | Component::CurDir))
        .collect();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            return Err(ArchiveError::Security("Non-normal source ancestor".into()));
        };
        let name = CString::new(name.as_bytes())
            .map_err(|_| ArchiveError::Security("NUL source component".into()))?;
        let last = index + 1 == components.len();
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if last { 0 } else { libc::O_DIRECTORY };
        // SAFETY: directory owns its descriptor and name is NUL terminated.
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                Some(libc::ELOOP) => ArchiveError::SymlinkProhibited(absolute),
                _ => error.into(),
            });
        }
        // SAFETY: openat returned a new descriptor owned by this File.
        directory = unsafe { File::from_raw_fd(fd) };
    }
    let metadata = directory.metadata()?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ArchiveError::SpecialDeviceProhibited(absolute));
    }
    Ok(directory)
}

#[cfg(windows)]
pub(super) fn open_source(path: &Path) -> Result<File, ArchiveError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const REPARSE_POINT: u32 = 0x400;
    // Directories need BACKUP_SEMANTICS to open; OPEN_REPARSE_POINT opens a
    // link itself instead of its target so it can be rejected.
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let absolute = crate::secure_fs::absolute_entry(path)?;
    let mut current = PathBuf::new();
    for component in absolute.components() {
        current.push(component);
        if !matches!(component, std::path::Component::Normal(_)) {
            continue;
        }
        if std::fs::symlink_metadata(&current)?.file_attributes() & REPARSE_POINT != 0 {
            return Err(ArchiveError::SymlinkProhibited(current));
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(&absolute)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(ArchiveError::SymlinkProhibited(absolute));
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ArchiveError::SpecialDeviceProhibited(absolute));
    }
    Ok(file)
}

/// Create a staged archive output without following or replacing anything.
pub(super) fn create_staging(path: &Path) -> Result<File, ArchiveError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    Ok(options.open(path)?)
}

/// Read until `buffer` is full or the reader reaches EOF.
pub(super) fn read_prefix<R: Read>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Apply a normalized mode to an entry created inside private staging; failures propagate.
pub(super) fn set_safe_permissions(path: &Path, mode: u32) -> Result<(), ArchiveError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

pub(super) fn copy_bounded<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    limits: &ArchiveLimits,
    total: &mut u64,
    compressed: u64,
    ratio: bool,
    token: Option<&CancellationToken>,
) -> Result<u64, ArchiveError> {
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        cancelled(token)?;
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes = bytes
            .checked_add(count as u64)
            .ok_or_else(|| ArchiveError::QuotaExceeded("entry byte overflow".into()))?;
        *total = total
            .checked_add(count as u64)
            .ok_or_else(|| ArchiveError::QuotaExceeded("total byte overflow".into()))?;
        enforce_inspection_limits(limits, 0, bytes, *total, compressed, ratio)?;
        writer.write_all(&buffer[..count])?;
    }
    cancelled(token)?;
    Ok(bytes)
}

/// Caps the furthest byte a staged archive may occupy. Seeking (ZIP header
/// back-patching) is allowed; only writes past the budget are refused.
pub(super) struct BoundedWriter<W> {
    inner: W,
    limit: u64,
    position: u64,
}
impl<W> BoundedWriter<W> {
    pub(super) fn new(inner: W, limit: u64) -> Self {
        Self {
            inner,
            limit,
            position: 0,
        }
    }
}
impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let end = self
            .position
            .checked_add(buffer.len() as u64)
            .ok_or_else(|| io::Error::other("archive output position overflow"))?;
        if end > self.limit {
            return Err(io::Error::other("archive output exceeds its byte budget"));
        }
        let count = self.inner.write(buffer)?;
        self.position += count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl<W: Seek> Seek for BoundedWriter<W> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.position = self.inner.seek(target)?;
        Ok(self.position)
    }
}

/// Streams one creation source under cancellation, entry/total quotas, and a
/// fixed expected length so a growing file cannot desynchronize TAR framing.
pub(super) struct CreationReader<'a, R> {
    inner: &'a mut R,
    limits: ArchiveLimits,
    total: &'a mut u64,
    token: &'a CancellationToken,
    expected: u64,
    pub(super) bytes: u64,
}
impl<'a, R: Read> CreationReader<'a, R> {
    pub(super) fn new(
        inner: &'a mut R,
        limits: ArchiveLimits,
        total: &'a mut u64,
        token: &'a CancellationToken,
        expected: u64,
    ) -> Self {
        Self {
            inner,
            limits,
            total,
            token,
            expected,
            bytes: 0,
        }
    }
}
impl<R: Read> Read for CreationReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.token.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "archive creation cancelled",
            ));
        }
        // Allow one byte beyond the expected length so growth is detected, not truncated.
        let allowed = self.expected.saturating_add(1).saturating_sub(self.bytes);
        let window = buffer
            .len()
            .min(usize::try_from(allowed).unwrap_or(usize::MAX));
        if window == 0 {
            return Err(io::Error::other("source grew during archive creation"));
        }
        let count = self.inner.read(&mut buffer[..window])?;
        self.bytes += count as u64;
        if self.bytes > self.expected {
            return Err(io::Error::other("source grew during archive creation"));
        }
        *self.total = self.total.saturating_add(count as u64);
        enforce_inspection_limits(&self.limits, 0, self.bytes, *self.total, 0, false)
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(count)
    }
}

#[derive(Default)]
pub(super) struct Namespace {
    // (directory, explicitly present). Implicit ancestors consume the same quota.
    paths: HashMap<PathBuf, (bool, bool)>,
    name_bytes: u64,
}
impl Namespace {
    pub(super) fn insert(
        &mut self,
        raw: &str,
        directory: bool,
        limits: &ArchiveLimits,
    ) -> Result<PathBuf, ArchiveError> {
        if raw.len() > 4096 {
            return Err(ArchiveError::QuotaExceeded(
                "archive path exceeds 4096 bytes".into(),
            ));
        }
        let path = validate_entry_path(raw)?;
        if path.components().count() > 128 {
            return Err(ArchiveError::QuotaExceeded(
                "archive path exceeds 128 components".into(),
            ));
        }
        let mut ancestors: Vec<_> = path
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        ancestors.reverse();
        for ancestor in ancestors {
            self.add(ancestor, true, false, limits)?;
        }
        self.add(&path, directory, true, limits)?;
        Ok(path)
    }
    fn add(
        &mut self,
        path: &Path,
        directory: bool,
        explicit: bool,
        limits: &ArchiveLimits,
    ) -> Result<(), ArchiveError> {
        if let Some((old_directory, old_explicit)) = self.paths.get_mut(path) {
            if !*old_directory || !directory || (explicit && *old_explicit) {
                return Err(ArchiveError::DuplicateEntry(path.to_path_buf()));
            }
            *old_explicit |= explicit;
            return Ok(());
        }
        if self.paths.len() as u64 >= limits.max_files {
            return Err(ArchiveError::QuotaExceeded(
                "archive namespace exceeds entry limit".into(),
            ));
        }
        self.name_bytes = self
            .name_bytes
            .saturating_add(path.as_os_str().len() as u64);
        if self.name_bytes > METADATA_LIMIT {
            return Err(ArchiveError::QuotaExceeded(
                "archive namespace exceeds memory budget".into(),
            ));
        }
        self.paths.insert(path.to_path_buf(), (directory, explicit));
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// True when `block` is a checksum-valid ustar/GNU header (used to sniff TAR inside GZIP).
pub(super) fn is_tar_header(block: &[u8]) -> bool {
    let Ok(block) = <&[u8; 512]>::try_from(block) else {
        return false;
    };
    let header = Header::from_byte_slice(block);
    (header.as_ustar().is_some() || header.as_gnu().is_some())
        && header.cksum().is_ok_and(|sum| sum == header_sum(block))
}

fn header_sum(block: &[u8; 512]) -> u32 {
    block[..148]
        .iter()
        .chain(block[156..].iter())
        .map(|&b| u32::from(b))
        .sum::<u32>()
        + 8 * 32
}

/// Framing-aware gate: payload bytes are never mistaken for headers. All reads,
/// including tar's internal metadata allocations and skipped bodies, pass here.
/// It mirrors tar 0.4.46 framing: extension headers are recognized only for
/// ustar/GNU magic, and a PAX `size` overrides the next member's header size.
pub(super) struct TarGate<R> {
    inner: R,
    limits: ArchiveLimits,
    token: Option<CancellationToken>,
    compressed: u64,
    ratio: bool,
    decoded: u64,
    metadata: u64,
    headers: u64,
    remaining: u64,
    pending: io::Cursor<Vec<u8>>,
    pax_size: Option<u64>,
    ended: bool,
}
impl<R: Read> TarGate<R> {
    pub(super) fn new(
        inner: R,
        limits: ArchiveLimits,
        token: Option<&CancellationToken>,
        compressed: u64,
        ratio: bool,
    ) -> Self {
        Self {
            inner,
            limits,
            token: token.cloned(),
            compressed,
            ratio,
            decoded: 0,
            metadata: 0,
            headers: 0,
            remaining: 0,
            pending: io::Cursor::new(Vec::new()),
            pax_size: None,
            ended: false,
        }
    }
    fn check_cancelled(&self) -> io::Result<()> {
        if self
            .token
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "archive cancelled",
            ));
        }
        Ok(())
    }
    fn charge(&mut self, bytes: usize) -> io::Result<()> {
        self.decoded = self
            .decoded
            .checked_add(bytes as u64)
            .ok_or_else(|| invalid("TAR byte overflow"))?;
        if self.decoded > stream_limit(&self.limits) {
            return Err(invalid("TAR decoded stream exceeds quota"));
        }
        if self.ratio
            && self.decoded >= self.limits.min_ratio_threshold_bytes
            && self.decoded as f64 / self.compressed.max(1) as f64 > self.limits.max_ratio
        {
            return Err(invalid("TAR decoded stream exceeds compression ratio"));
        }
        Ok(())
    }
    fn read_exact_counted(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        let mut offset = 0;
        while offset < buffer.len() {
            self.check_cancelled()?;
            let n = self.inner.read(&mut buffer[offset..])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated TAR body/header",
                ));
            }
            self.charge(n)?;
            offset += n;
        }
        Ok(())
    }
    fn header(&mut self) -> io::Result<bool> {
        let mut block = [0u8; 512];
        let first = self.inner.read(&mut block[..1])?;
        if first == 0 {
            if self.pax_size.is_some() {
                return Err(invalid("PAX header without a following member"));
            }
            return Ok(false);
        }
        self.charge(first)?;
        self.read_exact_counted(&mut block[1..])?;
        if block.iter().all(|&b| b == 0) {
            if self.pax_size.is_some() {
                return Err(invalid("PAX header without a following member"));
            }
            self.ended = true;
            self.pending = io::Cursor::new(block.to_vec());
            return Ok(true);
        }
        let header = Header::from_byte_slice(&block);
        if header.cksum()? != header_sum(&block) {
            return Err(invalid("TAR checksum mismatch"));
        }
        let kind = header.entry_type();
        let recognized = header.as_ustar().is_some() || header.as_gnu().is_some();
        let extension = recognized
            && (kind.is_gnu_longname() || kind.is_gnu_longlink() || kind.is_pax_local_extensions());
        if !extension
            && !kind.is_file()
            && !kind.is_contiguous()
            && !kind.is_dir()
            && !kind.is_symlink()
            && !kind.is_hard_link()
        {
            return Err(invalid(
                "TAR sparse, global PAX or special entry prohibited",
            ));
        }
        self.headers = self.headers.saturating_add(1);
        if self.headers > self.limits.max_files.saturating_mul(4).saturating_add(32) {
            return Err(invalid("TAR header count exceeds quota"));
        }
        let size = if extension {
            header.entry_size()?
        } else {
            self.pax_size
                .take()
                .map_or_else(|| header.entry_size(), Ok)?
        };
        let padded = size
            .checked_add(511)
            .ok_or_else(|| invalid("TAR size overflow"))?
            & !511;
        if extension {
            self.metadata = self.metadata.saturating_add(size);
            if size > HEADER_LIMIT || self.metadata > METADATA_LIMIT {
                return Err(invalid("TAR metadata exceeds quota"));
            }
            let mut pending = Vec::with_capacity(512 + padded as usize);
            pending.extend_from_slice(&block);
            pending.resize(512 + padded as usize, 0);
            self.read_exact_counted(&mut pending[512..])?;
            if kind.is_pax_local_extensions() {
                self.pax_size = pax_size(&pending[512..512 + size as usize])?;
            }
            self.pending = io::Cursor::new(pending);
        } else {
            if size > self.limits.max_entry_bytes {
                return Err(invalid("TAR entry exceeds quota"));
            }
            if kind.is_dir() && size != 0 {
                return Err(invalid("TAR directory has a payload"));
            }
            self.remaining = padded;
            self.pending = io::Cursor::new(block.to_vec());
        }
        Ok(true)
    }
}

/// Strict length-framed PAX parser. Records tar's newline-split parser would
/// read differently (embedded newlines, missing `=`) are rejected so both
/// parsers always agree on the effective member size.
fn pax_size(mut data: &[u8]) -> io::Result<Option<u64>> {
    let mut size = None;
    while !data.is_empty() {
        let space = data
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| invalid("invalid PAX record"))?;
        let length = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| invalid("invalid PAX length"))?;
        if length <= space + 1 || length > data.len() || data[length - 1] != b'\n' {
            return Err(invalid("invalid PAX bounds"));
        }
        let record = &data[space + 1..length - 1];
        if record.contains(&b'\n') || !record.contains(&b'=') {
            return Err(invalid("invalid PAX record"));
        }
        if record.starts_with(b"GNU.sparse.") {
            return Err(invalid("PAX sparse members prohibited"));
        }
        if let Some(value) = record.strip_prefix(b"size=") {
            if size.is_some() {
                return Err(invalid("duplicate PAX size"));
            }
            size = Some(
                std::str::from_utf8(value)
                    .ok()
                    .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("invalid PAX size"))?,
            );
        }
        data = &data[length..];
    }
    Ok(size)
}
impl<R: Read> Read for TarGate<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.check_cancelled()?;
        let pending = self.pending.read(buffer)?;
        if pending != 0 {
            return Ok(pending);
        }
        if self.ended {
            let n = self.inner.read(buffer)?;
            self.charge(n)?;
            if buffer[..n].iter().any(|&b| b != 0) {
                return Err(invalid("nonzero bytes after TAR terminator"));
            }
            return Ok(n);
        }
        if self.remaining != 0 {
            let count = buffer.len().min(self.remaining.min(64 * 1024) as usize);
            let n = self.inner.read(&mut buffer[..count])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated TAR body",
                ));
            }
            self.charge(n)?;
            self.remaining -= n as u64;
            return Ok(n);
        }
        if !self.header()? {
            return Ok(0);
        }
        self.pending.read(buffer)
    }
}

/// Preflight central-directory allocation before ZipArchive constructs its index.
pub(super) fn preflight_zip(
    file: &mut File,
    limits: &ArchiveLimits,
    token: Option<&CancellationToken>,
) -> Result<(), ArchiveError> {
    let length = file.metadata()?.len();
    let suffix_len = length.min(65_557) as usize;
    file.seek(SeekFrom::End(-(suffix_len as i64)))?;
    let mut suffix = vec![0; suffix_len];
    file.read_exact(&mut suffix)?;
    let index = (0..suffix.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            &suffix[i..i + 4] == b"PK\x05\x06"
                && i + 22 + u16::from_le_bytes([suffix[i + 20], suffix[i + 21]]) as usize
                    == suffix.len()
        })
        .ok_or_else(|| ArchiveError::Validation("ZIP end directory missing".into()))?;
    let end = length - suffix_len as u64 + index as u64;
    let eocd = &suffix[index..];
    let u16_at = |i| u16::from_le_bytes([eocd[i], eocd[i + 1]]);
    let u32_at = |i| u32::from_le_bytes(eocd[i..i + 4].try_into().expect("fixed EOCD slice"));
    if u16_at(4) != 0 || u16_at(6) != 0 || u16_at(8) != u16_at(10) {
        return Err(ArchiveError::Security("split ZIP prohibited".into()));
    }
    let mut count = u64::from(u16_at(10));
    let mut size = u64::from(u32_at(12));
    let mut offset = u64::from(u32_at(16));
    if count == 0xffff || size == 0xffff_ffff || offset == 0xffff_ffff {
        if end < 20 {
            return Err(ArchiveError::Validation("missing ZIP64 locator".into()));
        }
        file.seek(SeekFrom::Start(end - 20))?;
        let mut locator = [0u8; 20];
        file.read_exact(&mut locator)?;
        if &locator[..4] != b"PK\x06\x07"
            || locator[4..8] != [0; 4]
            || locator[16..20] != [1, 0, 0, 0]
        {
            return Err(ArchiveError::Validation("invalid ZIP64 locator".into()));
        }
        let position = u64::from_le_bytes(locator[8..16].try_into().expect("ZIP64 offset"));
        if position.checked_add(56).is_none_or(|p| p > end - 20) {
            return Err(ArchiveError::Validation("invalid ZIP64 bounds".into()));
        }
        file.seek(SeekFrom::Start(position))?;
        let mut record = [0u8; 56];
        file.read_exact(&mut record)?;
        if &record[..4] != b"PK\x06\x06"
            || record[16..24] != [0; 8]
            || record[24..32] != record[32..40]
        {
            return Err(ArchiveError::Validation("invalid ZIP64 directory".into()));
        }
        count = u64::from_le_bytes(record[32..40].try_into().expect("ZIP64 count"));
        size = u64::from_le_bytes(record[40..48].try_into().expect("ZIP64 size"));
        offset = u64::from_le_bytes(record[48..56].try_into().expect("ZIP64 offset"));
    }
    if count > limits.max_files
        || size > METADATA_LIMIT
        || offset.checked_add(size).is_none_or(|p| p > end)
    {
        return Err(ArchiveError::QuotaExceeded(
            "ZIP directory exceeds bounds".into(),
        ));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut consumed = 0u64;
    for _ in 0..count {
        cancelled(token)?;
        let mut header = [0u8; 46];
        file.read_exact(&mut header)?;
        if &header[..4] != b"PK\x01\x02" {
            return Err(ArchiveError::Validation(
                "invalid ZIP central header".into(),
            ));
        }
        let name = u16::from_le_bytes([header[28], header[29]]) as u64;
        let extra = u16::from_le_bytes([header[30], header[31]]) as u64;
        let comment = u16::from_le_bytes([header[32], header[33]]) as u64;
        consumed = consumed.saturating_add(46 + name + extra + comment);
        if name > 4096 || consumed > size {
            return Err(ArchiveError::QuotaExceeded(
                "ZIP entry metadata exceeds bounds".into(),
            ));
        }
        file.seek(SeekFrom::Current((name + extra + comment) as i64))?;
    }
    if consumed != size {
        return Err(ArchiveError::Validation(
            "ZIP directory count/size mismatch".into(),
        ));
    }
    file.rewind()?;
    Ok(())
}

/// Atomically publish a staged directory; any existing destination, including
/// an empty directory, is a collision rather than a replacement target.
pub(super) fn publish_directory(source: &Path, destination: &Path) -> Result<(), ArchiveError> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| ArchiveError::Security("NUL publication path".into()))?;
        let target = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| ArchiveError::Security("NUL publication path".into()))?;
        // SAFETY: both names are NUL terminated and remain alive for the call.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::AlreadyExists {
            return Err(ArchiveError::Overwrite(destination.to_path_buf()));
        }
        Err(error.into())
    }
    #[cfg(windows)]
    {
        // MoveFileExW without REPLACE_EXISTING is atomic on one volume and
        // fails when the destination exists, directories included.
        match crate::secure_fs::rename_noreplace(source, destination) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Err(ArchiveError::Overwrite(destination.to_path_buf()))
            }
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (source, destination);
        Err(ArchiveError::Security(
            "atomic directory no-replace unavailable".into(),
        ))
    }
}
