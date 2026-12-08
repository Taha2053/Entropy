use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use tar::{Archive, Header};
use tokio_util::sync::CancellationToken;

use super::io::{cancelled, copy_bounded, set_safe_permissions, stream_limit};
use super::limits::METADATA_LIMIT;
use super::namespace::{Namespace, create_extracted_dir, create_extracted_file};
use super::{
    ArchiveBackend, ArchiveEntryInfo, ArchiveError, ArchiveInspection, ArchiveInspectionFormat,
    ArchiveLimits,
};

const HEADER_LIMIT: u64 = 64 * 1024;

impl ArchiveBackend {
    pub(super) fn process_tar(
        &self,
        path: &Path,
        destination: Option<&Path>,
        token: Option<&CancellationToken>,
        compressed: u64,
        format: ArchiveInspectionFormat,
    ) -> Result<(ArchiveInspection, u64), ArchiveError> {
        let compressed_container = matches!(
            format,
            ArchiveInspectionFormat::TarGz | ArchiveInspectionFormat::Rar
        );
        let mut entries = Vec::new();
        let mut total = 0u64;
        let mut links_skipped = 0;
        let passes = if destination.is_some() { 2 } else { 1 };
        for pass in 0..passes {
            let mut namespace = Namespace::default();
            let mut pass_total = 0u64;
            let mut link_bytes = 0;
            let gate = TarGate::new(
                BufReader::new(File::open(path)?),
                self.limits,
                token,
                compressed,
                compressed_container,
            );
            let mut archive = Archive::new(gate);
            for entry in archive.entries()? {
                cancelled(token)?;
                let mut entry = entry?;
                let entry_path = entry.path()?;
                let raw = entry_path
                    .to_str()
                    .ok_or_else(|| ArchiveError::Security("TAR path is not UTF-8".into()))?;
                let kind = entry.header().entry_type();
                let directory = kind.is_dir();
                let link = kind.is_symlink() || kind.is_hard_link();
                let safe = namespace.insert(raw, directory, &self.limits)?;
                if link && destination.is_none() {
                    return Err(if kind.is_symlink() {
                        ArchiveError::SymlinkProhibited(safe)
                    } else {
                        ArchiveError::HardlinkProhibited(safe)
                    });
                }
                let mode = if link { 0 } else { entry.header().mode()? };
                let expected = entry.size(); // Includes PAX's effective size override.
                let mut output = if pass == 1 && !directory && !link {
                    let root = destination.expect("second pass has destination");
                    Some(create_extracted_file(root, Path::new(&safe))?)
                } else {
                    None
                };
                if pass == 1 && directory {
                    let root = destination.expect("second pass has destination");
                    create_extracted_dir(root, Path::new(&safe))?;
                }
                let bytes = match output.as_mut() {
                    Some(output) => copy_bounded(
                        &mut entry,
                        output,
                        &self.limits,
                        &mut pass_total,
                        compressed,
                        compressed_container,
                        token,
                    )?,
                    None => copy_bounded(
                        &mut entry,
                        &mut io::sink(),
                        &self.limits,
                        &mut pass_total,
                        compressed,
                        compressed_container,
                        token,
                    )?,
                };
                if bytes != expected {
                    return Err(ArchiveError::Validation("truncated TAR entry".into()));
                }
                if link {
                    // The link's name and body still consume namespace and byte budgets.
                    link_bytes += bytes;
                    if pass == 0 {
                        links_skipped += 1;
                    }
                    continue;
                }
                if pass == 0 {
                    entries.push(ArchiveEntryInfo {
                        name: safe.to_string_lossy().into_owned(),
                        uncompressed_size: bytes,
                        compressed_size: None,
                        is_dir: directory,
                        mode: Some(mode),
                    });
                } else {
                    set_safe_permissions(
                        &destination.expect("second pass has destination").join(safe),
                        if directory || mode & 0o111 != 0 {
                            0o755
                        } else {
                            0o644
                        },
                    )?;
                }
            }
            // The iterator stops at its first zero header; the gate drains and
            // validates trailing padding rather than silently accepting payloads.
            let mut gate = archive.into_inner();
            let mut discard = [0u8; 64 * 1024];
            while gate.read(&mut discard)? != 0 {
                cancelled(token)?;
            }
            total = pass_total - link_bytes;
        }
        cancelled(token)?;
        Ok((
            ArchiveInspection {
                format,
                entry_count: entries.len() as u64,
                total_uncompressed_bytes: total,
                total_compressed_bytes: compressed,
                entries,
            },
            links_skipped,
        ))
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
struct TarGate<R> {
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
    fn new(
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
