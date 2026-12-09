use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use tokio_util::sync::CancellationToken;
use zip::read::ZipArchive;

use super::io::{cancelled, copy_bounded, set_safe_permissions};
use super::limits::{METADATA_LIMIT, enforce_inspection_limits};
use super::namespace::{Namespace, create_extracted_dir, create_extracted_file};
use super::{
    ArchiveBackend, ArchiveEntryInfo, ArchiveError, ArchiveInspection, ArchiveInspectionFormat,
    ArchiveLimits,
};

impl ArchiveBackend {
    pub(super) fn process_zip(
        &self,
        file: &mut File,
        destination: Option<&Path>,
        token: Option<&CancellationToken>,
        compressed: u64,
    ) -> Result<(ArchiveInspection, u64), ArchiveError> {
        preflight_zip(file, &self.limits, token)?;
        let mut archive = ZipArchive::new(BufReader::new(file))?;
        if archive.len() as u64 > self.limits.max_files {
            return Err(ArchiveError::QuotaExceeded(
                "ZIP directory exceeds bounds".into(),
            ));
        }
        if archive.has_duplicate_names() {
            return Err(ArchiveError::Security("ZIP duplicate names".into()));
        }
        let mut entries = Vec::new();
        let mut total = 0;
        let mut links_skipped = 0;
        for pass in 0..if destination.is_some() { 2 } else { 1 } {
            let mut namespace = Namespace::default();
            let mut pass_total = 0;
            let mut link_bytes = 0;
            for index in 0..archive.len() {
                cancelled(token)?;
                let mut entry = archive.by_index(index)?;
                let directory = entry.is_dir();
                let mode = entry
                    .unix_mode()
                    .unwrap_or(if directory { 0o40755 } else { 0o100644 });
                let kind = mode & 0o170000;
                let link = kind == 0o120000;
                let directory = directory && !link;
                let safe = namespace.insert(&entry.name()?, directory, &self.limits)?;
                if link {
                    if destination.is_none() {
                        return Err(ArchiveError::SymlinkProhibited(safe));
                    }
                } else if kind != 0 && kind != if directory { 0o040000 } else { 0o100000 } {
                    return Err(ArchiveError::SpecialDeviceProhibited(safe));
                }
                let packed = entry.compressed_size();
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
                        packed,
                        true,
                        token,
                    )?,
                    None => copy_bounded(
                        &mut entry,
                        &mut io::sink(),
                        &self.limits,
                        &mut pass_total,
                        packed,
                        true,
                        token,
                    )?,
                };
                if bytes != entry.size() || (directory && bytes != 0) {
                    return Err(ArchiveError::Validation("ZIP entry size mismatch".into()));
                }
                enforce_inspection_limits(&self.limits, 0, bytes, pass_total, compressed, true)?;
                if link {
                    // ZIP stores the link target as payload; validate CRC and quotas without using it.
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
                        compressed_size: Some(packed),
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
            total = pass_total - link_bytes;
        }
        Ok((
            ArchiveInspection {
                format: ArchiveInspectionFormat::Zip,
                entry_count: entries.len() as u64,
                total_uncompressed_bytes: total,
                total_compressed_bytes: compressed,
                entries,
            },
            links_skipped,
        ))
    }
}

/// Preflight central-directory allocation before ZipArchive constructs its index.
///
/// Every reader of untrusted ZIP containers must call this before
/// `ZipArchive::new`, which allocates its index from the directory it finds.
/// The reader is left at an unspecified position.
pub(crate) fn preflight_zip<R: Read + Seek>(
    file: &mut R,
    limits: &ArchiveLimits,
    token: Option<&CancellationToken>,
) -> Result<(), ArchiveError> {
    let length = file.seek(SeekFrom::End(0))?;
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
    // ZipArchive scans backwards with a looser rule and prefers a later
    // signature, so an end record hidden in the comment would make it index a
    // directory this preflight never bounded. Accept exactly one end record.
    if suffix[index + 4..].windows(4).any(|w| w == b"PK\x05\x06") {
        return Err(ArchiveError::Security(
            "ZIP comment contains an end-of-directory record".into(),
        ));
    }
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
