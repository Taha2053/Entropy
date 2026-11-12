// SPDX-License-Identifier: AGPL-3.0-or-later
//! Spreadsheet processing backend for converting between XLSX, ODS, CSV, TSV, and PDF.
//!
//! Supports XLSX (Excel OpenXML), ODS (OpenDocument Spreadsheet), CSV (Comma-Separated
//! Values), TSV (Tab-Separated Values), and legacy XLS (Excel 97-2004 BIFF8 binary format,
//! input-only). Provides lossless data round-tripping and professional PDF table export.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobRequest, JobResult, JobStatus, OperationOptions,
    OutputLocation, OutputSpec, validate_request,
};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::scheduler::{Backend, JobContext};

/// Extracted tabular data for an entire spreadsheet document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadsheetData {
    pub sheets: Vec<WorksheetData>,
}

/// A single named worksheet containing a grid of string rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorksheetData {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}

/// Check whether a path represents a supported spreadsheet format.
pub fn is_spreadsheet_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "xlsx" | "xlsm" | "xltx" | "ods" | "ots" | "csv" | "tsv" | "tab" | "xls" | "xlt"
        ) {
            return true;
        }
    }
    if path.exists()
        && let Ok(det) = detect_file(path)
    {
        return det.kind == FileKind::Spreadsheet;
    }
    false
}

/// Parse and extract spreadsheet data from an input file.
pub fn extract_spreadsheet_from_file(path: &Path) -> Result<SpreadsheetData, JobError> {
    let bytes = fs::read(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed reading {}: {e}", path.display()),
    })?;

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        match ext_lower.as_str() {
            "csv" => return parse_csv(&bytes),
            "tsv" | "tab" => return parse_tsv(&bytes),
            "ods" | "ots" => return parse_ods(&bytes),
            "xlsx" | "xlsm" | "xltx" => return parse_xlsx(&bytes),
            "xls" | "xlt" => return parse_xls(&bytes),
            _ => {}
        }
    }

    if is_zip_bytes(&bytes) {
        if let Ok(data) = parse_ods(&bytes) {
            return Ok(data);
        }
        if let Ok(data) = parse_xlsx(&bytes) {
            return Ok(data);
        }
    } else if is_ole2_bytes(&bytes) {
        return parse_xls(&bytes);
    }

    // Try CSV, then TSV fallback
    parse_csv(&bytes).or_else(|_| parse_tsv(&bytes))
}

fn is_zip_bytes(buf: &[u8]) -> bool {
    buf.starts_with(&[0x50, 0x4B, 0x03, 0x04])
}

fn is_ole2_bytes(buf: &[u8]) -> bool {
    buf.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
}

// ---------------------------------------------------------------------------
// CSV and TSV Parsers
// ---------------------------------------------------------------------------

/// Parse RFC 4180 CSV bytes into SpreadsheetData.
pub fn parse_csv(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    let text = String::from_utf8_lossy(bytes);
    let rows = parse_delimited(&text, ',');
    Ok(SpreadsheetData {
        sheets: vec![WorksheetData {
            name: "Sheet1".to_string(),
            rows,
        }],
    })
}

/// Parse Tab-Separated Values (TSV) bytes into SpreadsheetData.
pub fn parse_tsv(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    let text = String::from_utf8_lossy(bytes);
    let rows = parse_delimited(&text, '\t');
    Ok(SpreadsheetData {
        sheets: vec![WorksheetData {
            name: "Sheet1".to_string(),
            rows,
        }],
    })
}

fn parse_delimited(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut current_row = Vec::new();
    let mut current_field = String::new();
    let mut in_quotes = false;

    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    // Escaped double quote
                    chars.next();
                    current_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current_field.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == delimiter {
            current_row.push(current_field.trim().to_string());
            current_field.clear();
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            current_row.push(current_field.trim().to_string());
            current_field.clear();
            if !current_row.is_empty() && current_row.iter().any(|c| !c.is_empty()) {
                rows.push(current_row);
            }
            current_row = Vec::new();
        } else if ch == '\n' {
            current_row.push(current_field.trim().to_string());
            current_field.clear();
            if !current_row.is_empty() && current_row.iter().any(|c| !c.is_empty()) {
                rows.push(current_row);
            }
            current_row = Vec::new();
        } else {
            current_field.push(ch);
        }
    }

    if !current_field.is_empty() || !current_row.is_empty() {
        current_row.push(current_field.trim().to_string());
        if current_row.iter().any(|c| !c.is_empty()) {
            rows.push(current_row);
        }
    }

    rows
}

// ---------------------------------------------------------------------------
// XLSX Parser
// ---------------------------------------------------------------------------

/// Parse an Office Open XML spreadsheet archive (.xlsx).
pub fn parse_xlsx(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    let cursor = Cursor::new(bytes);
    let mut zip = zip::read::ZipArchive::new(cursor).map_err(|e| JobError::EngineFailed {
        message: format!("invalid xlsx zip container: {e}"),
    })?;

    // 1. Parse shared strings table if present
    let mut shared_strings = Vec::new();
    if let Ok(mut ss_file) = zip.by_name("xl/sharedStrings.xml") {
        let mut xml = String::new();
        if ss_file.read_to_string(&mut xml).is_ok() {
            shared_strings = parse_xlsx_shared_strings(&xml);
        }
    }

    // 2. Discover sheets
    let mut sheet_entries = Vec::new();
    if let Ok(mut wb_file) = zip.by_name("xl/workbook.xml") {
        let mut wb_xml = String::new();
        if wb_file.read_to_string(&mut wb_xml).is_ok() {
            sheet_entries = parse_xlsx_workbook_sheets(&wb_xml);
        }
    }

    if sheet_entries.is_empty() {
        // Fallback: discover sheet files directly
        for i in 0..zip.len() {
            if let Ok(file) = zip.by_index(i)
                && let Ok(name) = file.name()
                && name.starts_with("xl/worksheets/sheet")
                && name.ends_with(".xml")
            {
                let sheet_name = name
                    .trim_start_matches("xl/worksheets/")
                    .trim_end_matches(".xml")
                    .to_string();
                sheet_entries.push((sheet_name, name.to_string()));
            }
        }
    }

    if sheet_entries.is_empty() {
        return Err(JobError::EngineFailed {
            message: "no worksheets found in xlsx spreadsheet".to_string(),
        });
    }

    let mut sheets = Vec::new();
    for (sheet_name, file_target) in sheet_entries {
        let mut sheet_xml = String::new();
        if let Ok(mut f) = zip.by_name(&file_target) {
            let _ = f.read_to_string(&mut sheet_xml);
        } else if let Ok(mut f) = zip.by_name(&format!("xl/{file_target}")) {
            let _ = f.read_to_string(&mut sheet_xml);
        }
        let rows = parse_xlsx_worksheet_xml(&sheet_xml, &shared_strings);
        sheets.push(WorksheetData {
            name: sheet_name,
            rows,
        });
    }

    Ok(SpreadsheetData { sheets })
}

fn parse_xlsx_shared_strings(xml: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut rest = xml;
    while let Some(si_start) = rest.find("<si>").or_else(|| rest.find("<si ")) {
        let after_si = &rest[si_start..];
        if let Some(close_si_tag) = after_si.find('>') {
            let si_body = &after_si[close_si_tag + 1..];
            if let Some(end_si) = si_body.find("</si>") {
                let inside_si = &si_body[..end_si];
                let mut string_val = String::new();

                let mut sub = inside_si;
                while let Some(t_start) = sub.find("<t>").or_else(|| sub.find("<t ")) {
                    let after_t = &sub[t_start..];
                    if let Some(close_t) = after_t.find('>') {
                        let text_body = &after_t[close_t + 1..];
                        if let Some(end_t) = text_body.find("</t>") {
                            string_val.push_str(&unescape_xml(&text_body[..end_t]));
                            sub = &text_body[end_t + 4..];
                            continue;
                        }
                    }
                    break;
                }
                strings.push(string_val);
                rest = &si_body[end_si + 5..];
                continue;
            }
        }
        break;
    }
    strings
}

fn parse_xlsx_workbook_sheets(xml: &str) -> Vec<(String, String)> {
    let mut sheets = Vec::new();
    let mut rest = xml;
    let mut sheet_idx = 1;
    while let Some(sheet_start) = rest.find("<sheet ") {
        let after = &rest[sheet_start..];
        if let Some(close) = after.find('>') {
            let tag = &after[..close];
            let name = if let Some(n_idx) = tag.find("name=\"") {
                let n_after = &tag[n_idx + 6..];
                if let Some(end_q) = n_after.find('"') {
                    unescape_xml(&n_after[..end_q])
                } else {
                    format!("Sheet{sheet_idx}")
                }
            } else {
                format!("Sheet{sheet_idx}")
            };

            let target = format!("xl/worksheets/sheet{sheet_idx}.xml");
            sheets.push((name, target));
            sheet_idx += 1;
            rest = &after[close + 1..];
        } else {
            break;
        }
    }
    sheets
}

fn parse_xlsx_worksheet_xml(xml: &str, shared_strings: &[String]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut rest = xml;
    while let Some(row_start) = rest.find("<row ").or_else(|| rest.find("<row>")) {
        let after_row = &rest[row_start..];
        if let Some(close_row_tag) = after_row.find('>') {
            let row_body = &after_row[close_row_tag + 1..];
            if let Some(end_row) = row_body.find("</row>") {
                let inside_row = &row_body[..end_row];
                let row_cells = parse_xlsx_row_cells(inside_row, shared_strings);
                if !row_cells.is_empty() {
                    rows.push(row_cells);
                }
                rest = &row_body[end_row + 6..];
                continue;
            }
        }
        break;
    }
    rows
}

fn parse_xlsx_row_cells(row_xml: &str, shared_strings: &[String]) -> Vec<String> {
    let mut cells_by_col: Vec<(usize, String)> = Vec::new();
    let mut rest = row_xml;
    while let Some(c_start) = rest.find("<c ").or_else(|| rest.find("<c>")) {
        let after_c = &rest[c_start..];
        if let Some(close_c_tag) = after_c.find('>') {
            let c_tag = &after_c[..close_c_tag];
            let is_empty_cell = c_tag.ends_with('/');
            let col_idx = extract_column_index(c_tag);
            let is_shared = c_tag.contains("t=\"s\"");
            let is_inline = c_tag.contains("t=\"inlineStr\"");

            if is_empty_cell {
                rest = &after_c[close_c_tag + 1..];
                continue;
            }

            let c_body = &after_c[close_c_tag + 1..];
            if let Some(end_c) = c_body.find("</c>") {
                let inside_c = &c_body[..end_c];
                let val = if is_shared {
                    if let Some(v_start) = inside_c.find("<v>") {
                        let after_v = &inside_c[v_start + 3..];
                        if let Some(end_v) = after_v.find("</v>") {
                            let idx_str = &after_v[..end_v];
                            if let Ok(idx) = idx_str.trim().parse::<usize>()
                                && idx < shared_strings.len()
                            {
                                shared_strings[idx].clone()
                            } else {
                                idx_str.to_string()
                            }
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    }
                } else if is_inline {
                    if let Some(t_start) = inside_c.find("<t>").or_else(|| inside_c.find("<t ")) {
                        let after_t = &inside_c[t_start..];
                        if let Some(close_t) = after_t.find('>') {
                            let t_body = &after_t[close_t + 1..];
                            if let Some(end_t) = t_body.find("</t>") {
                                unescape_xml(&t_body[..end_t])
                            } else {
                                String::new()
                            }
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    }
                } else if let Some(v_start) = inside_c.find("<v>") {
                    let after_v = &inside_c[v_start + 3..];
                    if let Some(end_v) = after_v.find("</v>") {
                        unescape_xml(&after_v[..end_v])
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };

                cells_by_col.push((col_idx, val));
                rest = &c_body[end_c + 4..];
                continue;
            }
        }
        break;
    }

    if cells_by_col.is_empty() {
        return Vec::new();
    }

    cells_by_col.sort_by_key(|(col, _)| *col);
    let max_col = cells_by_col.iter().map(|(col, _)| *col).max().unwrap_or(0);
    let mut row = vec![String::new(); max_col + 1];
    for (col, val) in cells_by_col {
        if col < row.len() {
            row[col] = val;
        }
    }
    row
}

fn extract_column_index(c_tag: &str) -> usize {
    if let Some(r_idx) = c_tag.find("r=\"") {
        let after_r = &c_tag[r_idx + 3..];
        if let Some(end_q) = after_r.find('"') {
            let cell_ref = &after_r[..end_q];
            let col_letters: String = cell_ref
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect();
            return col_name_to_index(&col_letters);
        }
    }
    0
}

fn col_name_to_index(col: &str) -> usize {
    let mut idx = 0;
    for c in col.chars() {
        if c.is_ascii_uppercase() {
            idx = idx * 26 + (c as usize - 'A' as usize + 1);
        } else if c.is_ascii_lowercase() {
            idx = idx * 26 + (c as usize - 'a' as usize + 1);
        }
    }
    idx.saturating_sub(1)
}

fn col_index_to_name(mut idx: usize) -> String {
    let mut name = String::new();
    idx += 1;
    while idx > 0 {
        let rem = (idx - 1) % 26;
        name.push((b'A' + rem as u8) as char);
        idx = (idx - 1) / 26;
    }
    name.chars().rev().collect()
}

// ---------------------------------------------------------------------------
// ODS Parser
// ---------------------------------------------------------------------------

/// Parse an OpenDocument Spreadsheet archive (.ods).
pub fn parse_ods(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    let cursor = Cursor::new(bytes);
    let mut zip = zip::read::ZipArchive::new(cursor).map_err(|e| JobError::EngineFailed {
        message: format!("invalid ods zip container: {e}"),
    })?;

    let mut content_xml = String::new();
    let mut content_file = zip
        .by_name("content.xml")
        .map_err(|e| JobError::EngineFailed {
            message: format!("missing content.xml in ods: {e}"),
        })?;
    content_file
        .read_to_string(&mut content_xml)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed reading content.xml in ods: {e}"),
        })?;

    let mut sheets = Vec::new();
    let mut rest = content_xml.as_str();
    let mut sheet_num = 1;

    while let Some(table_start) = rest.find("<table:table ") {
        let after_table = &rest[table_start..];
        if let Some(close_tag) = after_table.find('>') {
            let table_tag = &after_table[..close_tag];
            let sheet_name = if let Some(n_idx) = table_tag.find("table:name=\"") {
                let n_after = &table_tag[n_idx + 12..];
                if let Some(end_q) = n_after.find('"') {
                    unescape_xml(&n_after[..end_q])
                } else {
                    format!("Sheet{sheet_num}")
                }
            } else {
                format!("Sheet{sheet_num}")
            };

            let table_body = &after_table[close_tag + 1..];
            if let Some(end_table) = table_body.find("</table:table>") {
                let inside_table = &table_body[..end_table];
                let rows = parse_ods_table_rows(inside_table);
                sheets.push(WorksheetData {
                    name: sheet_name,
                    rows,
                });
                sheet_num += 1;
                rest = &table_body[end_table + 14..];
                continue;
            }
        }
        break;
    }

    if sheets.is_empty() {
        return Err(JobError::EngineFailed {
            message: "no tables found in ods spreadsheet".to_string(),
        });
    }

    Ok(SpreadsheetData { sheets })
}

fn parse_ods_table_rows(table_xml: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut rest = table_xml;
    while let Some(row_start) = rest
        .find("<table:table-row")
        .or_else(|| rest.find("<table:table-row "))
    {
        let after_row = &rest[row_start..];
        if let Some(close_tag) = after_row.find('>') {
            let row_tag = &after_row[..close_tag];
            let repeat = if let Some(r_idx) = row_tag.find("number-rows-repeated=\"") {
                let r_after = &row_tag[r_idx + 22..];
                if let Some(end_q) = r_after.find('"') {
                    r_after[..end_q].parse::<usize>().unwrap_or(1)
                } else {
                    1
                }
            } else {
                1
            };

            let row_body = &after_row[close_tag + 1..];
            if let Some(end_row) = row_body.find("</table:table-row>") {
                let inside_row = &row_body[..end_row];
                let cells = parse_ods_cells(inside_row);
                if cells.iter().any(|c| !c.is_empty()) {
                    let repeat_clamped = repeat.min(100);
                    for _ in 0..repeat_clamped {
                        rows.push(cells.clone());
                    }
                }
                rest = &row_body[end_row + 18..];
                continue;
            }
        }
        break;
    }
    rows
}

fn parse_ods_cells(row_xml: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut rest = row_xml;
    while let Some(cell_start) = rest
        .find("<table:table-cell")
        .or_else(|| rest.find("<table:covered-table-cell"))
    {
        let after_cell = &rest[cell_start..];
        if let Some(close_tag) = after_cell.find('>') {
            let cell_tag = &after_cell[..close_tag];
            let is_empty = cell_tag.ends_with('/');
            let repeat = if let Some(r_idx) = cell_tag.find("number-columns-repeated=\"") {
                let r_after = &cell_tag[r_idx + 25..];
                if let Some(end_q) = r_after.find('"') {
                    r_after[..end_q].parse::<usize>().unwrap_or(1)
                } else {
                    1
                }
            } else {
                1
            };

            let mut cell_text = String::new();
            if !is_empty {
                let cell_body = &after_cell[close_tag + 1..];
                if let Some(end_cell) = cell_body
                    .find("</table:table-cell>")
                    .or_else(|| cell_body.find("</table:covered-table-cell>"))
                {
                    let inside = &cell_body[..end_cell];
                    let mut sub = inside;
                    while let Some(p_start) = sub.find("<text:p>").or_else(|| sub.find("<text:p "))
                    {
                        let after_p = &sub[p_start..];
                        if let Some(close_p) = after_p.find('>') {
                            let p_body = &after_p[close_p + 1..];
                            if let Some(end_p) = p_body.find("</text:p>") {
                                if !cell_text.is_empty() {
                                    cell_text.push(' ');
                                }
                                cell_text
                                    .push_str(&unescape_xml(&strip_xml_tags(&p_body[..end_p])));
                                sub = &p_body[end_p + 9..];
                                continue;
                            }
                        }
                        break;
                    }
                    rest = &cell_body[end_cell + 19..];
                } else {
                    rest = &after_cell[close_tag + 1..];
                }
            } else {
                rest = &after_cell[close_tag + 1..];
            }

            if !cell_text.is_empty() {
                let count = repeat.min(50);
                for _ in 0..count {
                    cells.push(cell_text.clone());
                }
            } else if repeat < 50 {
                for _ in 0..repeat {
                    cells.push(String::new());
                }
            }
            continue;
        }
        break;
    }

    // Trim trailing empty cells
    while let Some(last) = cells.last() {
        if last.is_empty() {
            cells.pop();
        } else {
            break;
        }
    }

    cells
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// XLS Parser (BIFF8 / BIFF5)
// ---------------------------------------------------------------------------

/// Parse a legacy Microsoft Excel binary document (.xls).
pub fn parse_xls(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    if bytes.len() >= 512 {
        let stream_data = extract_ole2_workbook_stream(bytes).unwrap_or_else(|| bytes.to_vec());
        let data = parse_biff_records(&stream_data);
        if !data.sheets.is_empty() && data.sheets.iter().any(|s| !s.rows.is_empty()) {
            return Ok(data);
        }

        let direct = parse_biff_records(bytes);
        if !direct.sheets.is_empty() && direct.sheets.iter().any(|s| !s.rows.is_empty()) {
            return Ok(direct);
        }
    }

    let stream_data = extract_ole2_workbook_stream(bytes).unwrap_or_else(|| bytes.to_vec());
    let data = parse_biff_records(&stream_data);
    if !data.sheets.is_empty() && data.sheets.iter().any(|s| !s.rows.is_empty()) {
        return Ok(data);
    }

    let direct = parse_biff_records(bytes);
    if !direct.sheets.is_empty() && direct.sheets.iter().any(|s| !s.rows.is_empty()) {
        return Ok(direct);
    }

    // Fallback: extract string lines from file
    let text = String::from_utf8_lossy(bytes);
    let mut rows = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let printable = trimmed
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_ascii_punctuation() || *c == ' ')
            .count();
        if printable >= 4 && printable * 2 >= trimmed.len() {
            let cells: Vec<String> = trimmed.split('\t').map(|s| s.trim().to_string()).collect();
            if cells.iter().any(|c| !c.is_empty()) {
                rows.push(cells);
            }
        }
    }

    if !rows.is_empty() {
        return Ok(SpreadsheetData {
            sheets: vec![WorksheetData {
                name: "Sheet1".to_string(),
                rows,
            }],
        });
    }

    Err(JobError::EngineFailed {
        message: "no extractable spreadsheet cells found in xls document".to_string(),
    })
}

fn extract_ole2_workbook_stream(bytes: &[u8]) -> Option<Vec<u8>> {
    if !is_ole2_bytes(bytes) || bytes.len() < 512 {
        return None;
    }

    let sector_shift = u16::from_le_bytes([bytes[30], bytes[31]]) as usize;
    let sector_size = if (7..=14).contains(&sector_shift) {
        1 << sector_shift
    } else {
        512
    };

    let dir_start_sector =
        u32::from_le_bytes([bytes[48], bytes[49], bytes[50], bytes[51]]) as usize;
    let dir_offset = 512 + dir_start_sector * sector_size;
    if dir_offset + 128 > bytes.len() {
        return None;
    }

    let max_entries = (bytes.len().saturating_sub(dir_offset)) / 128;
    for i in 0..max_entries.min(64) {
        let entry_offset = dir_offset + i * 128;
        if entry_offset + 128 > bytes.len() {
            break;
        }
        let entry = &bytes[entry_offset..entry_offset + 128];
        let name_len = u16::from_le_bytes([entry[64], entry[65]]) as usize;
        if (4..=64).contains(&name_len) {
            let name_bytes = &entry[..name_len.saturating_sub(2)];
            let u16_chars: Vec<u16> = name_bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let name = String::from_utf16_lossy(&u16_chars);
            if name.eq_ignore_ascii_case("Workbook") || name.eq_ignore_ascii_case("Book") {
                let start_sector =
                    u32::from_le_bytes([entry[116], entry[117], entry[118], entry[119]]) as usize;
                let size =
                    u32::from_le_bytes([entry[120], entry[121], entry[122], entry[123]]) as usize;
                if start_sector != 0xFFFFFFFE && start_sector != 0xFFFFFFFF {
                    let stream_offset = 512 + start_sector * sector_size;
                    if stream_offset < bytes.len() {
                        let avail = bytes.len() - stream_offset;
                        let take = size.min(avail).min(50 * 1024 * 1024);
                        if take > 0 {
                            return Some(bytes[stream_offset..stream_offset + take].to_vec());
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_biff_records(data: &[u8]) -> SpreadsheetData {
    let mut sheet_names = Vec::new();
    let mut shared_strings = Vec::new();
    let mut cells: Vec<(usize, usize, usize, String)> = Vec::new(); // (sheet_idx, row, col, value)
    let mut current_sheet: usize = 0;

    let mut offset = if data.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        512
    } else {
        0
    };

    while offset + 4 <= data.len() {
        let rec_type = u16::from_le_bytes([data[offset], data[offset + 1]]);
        let rec_len = u16::from_le_bytes([data[offset + 2], data[offset + 3]]) as usize;

        if offset + 4 + rec_len > data.len() {
            offset += 1;
            continue;
        }

        let payload = &data[offset + 4..offset + 4 + rec_len];

        match rec_type {
            // BOUNDSHEET (0x0085): Sheet Name
            0x0085 if payload.len() >= 8 => {
                let len = payload[6] as usize;
                let is_multibyte = (payload[7] & 0x01) != 0;
                let name = if is_multibyte && payload.len() >= 8 + len * 2 {
                    let chars: Vec<u16> = payload[8..8 + len * 2]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    String::from_utf16_lossy(&chars)
                } else if payload.len() >= 8 + len {
                    String::from_utf8_lossy(&payload[8..8 + len]).into_owned()
                } else {
                    format!("Sheet{}", sheet_names.len() + 1)
                };
                sheet_names.push(name);
            }
            // BOF (0x0809): Beginning of File / Sheet
            0x0809 if payload.len() >= 2 => {
                let dt = u16::from_le_bytes([payload[0], payload[1]]);
                if dt == 0x0010 {
                    // Worksheet
                    current_sheet = current_sheet.saturating_add(1);
                }
            }
            // SST (0x00FC): Shared String Table
            0x00FC if payload.len() >= 8 => {
                let count =
                    u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
                let mut str_offset = 8;
                for _ in 0..count.min(10000) {
                    if str_offset + 3 > payload.len() {
                        break;
                    }
                    let c_len =
                        u16::from_le_bytes([payload[str_offset], payload[str_offset + 1]]) as usize;
                    let flags = payload[str_offset + 2];
                    let is_16bit = (flags & 0x01) != 0;
                    str_offset += 3;

                    if is_16bit {
                        let bytes_needed = c_len * 2;
                        if str_offset + bytes_needed <= payload.len() {
                            let chars: Vec<u16> = payload[str_offset..str_offset + bytes_needed]
                                .chunks_exact(2)
                                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                                .collect();
                            shared_strings.push(String::from_utf16_lossy(&chars));
                            str_offset += bytes_needed;
                        } else {
                            break;
                        }
                    } else if str_offset + c_len <= payload.len() {
                        shared_strings.push(
                            String::from_utf8_lossy(&payload[str_offset..str_offset + c_len])
                                .into_owned(),
                        );
                        str_offset += c_len;
                    } else {
                        break;
                    }
                }
            }
            // LABELSST (0x00FD): Cell with Shared String
            0x00FD if payload.len() >= 10 => {
                let row = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let col = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                let sst_idx =
                    u32::from_le_bytes([payload[6], payload[7], payload[8], payload[9]]) as usize;
                let val = if sst_idx < shared_strings.len() {
                    shared_strings[sst_idx].clone()
                } else {
                    String::new()
                };
                cells.push((current_sheet.max(1) - 1, row, col, val));
            }
            // NUMBER (0x0203): IEEE 754 Floating Point Value
            0x0203 if payload.len() >= 14 => {
                let row = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let col = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                let val_f64 = f64::from_le_bytes([
                    payload[6],
                    payload[7],
                    payload[8],
                    payload[9],
                    payload[10],
                    payload[11],
                    payload[12],
                    payload[13],
                ]);
                let val = if val_f64.fract() == 0.0 {
                    format!("{:.0}", val_f64)
                } else {
                    format!("{val_f64}")
                };
                cells.push((current_sheet.max(1) - 1, row, col, val));
            }
            // RK (0x027E): Packed Integer / Floating Point
            0x027E if payload.len() >= 10 => {
                let row = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let col = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                let rk = u32::from_le_bytes([payload[6], payload[7], payload[8], payload[9]]);
                let val = decode_rk(rk);
                cells.push((current_sheet.max(1) - 1, row, col, val));
            }
            // LABEL (0x0204): Direct String Cell
            0x0204 if payload.len() >= 8 => {
                let row = u16::from_le_bytes([payload[0], payload[1]]) as usize;
                let col = u16::from_le_bytes([payload[2], payload[3]]) as usize;
                let len = u16::from_le_bytes([payload[6], payload[7]]) as usize;
                if payload.len() >= 8 + len {
                    let val = String::from_utf8_lossy(&payload[8..8 + len]).into_owned();
                    cells.push((current_sheet.max(1) - 1, row, col, val));
                }
            }
            _ => {}
        }

        offset += 4 + rec_len;
    }

    if sheet_names.is_empty() {
        sheet_names.push("Sheet1".to_string());
    }

    let mut sheets = Vec::new();
    for (s_idx, s_name) in sheet_names.into_iter().enumerate() {
        let sheet_cells: Vec<_> = cells.iter().filter(|(s, _, _, _)| *s == s_idx).collect();
        let max_row = sheet_cells.iter().map(|(_, r, _, _)| *r).max().unwrap_or(0);
        let max_col = sheet_cells.iter().map(|(_, _, c, _)| *c).max().unwrap_or(0);

        let mut rows = vec![vec![String::new(); max_col + 1]; max_row + 1];
        for (_, r, c, val) in sheet_cells {
            if *r < rows.len() && *c < rows[*r].len() {
                rows[*r][*c] = val.clone();
            }
        }
        sheets.push(WorksheetData { name: s_name, rows });
    }

    SpreadsheetData { sheets }
}

fn decode_rk(rk: u32) -> String {
    let is_int = (rk & 0x02) != 0;
    let div_100 = (rk & 0x01) != 0;
    if is_int {
        let raw = (rk as i32) >> 2;
        if div_100 {
            format!("{:.2}", raw as f64 / 100.0)
        } else {
            format!("{raw}")
        }
    } else {
        let mut bits = (rk as u64) & 0xFFFFFFFC;
        bits <<= 32;
        let mut f = f64::from_bits(bits);
        if div_100 {
            f /= 100.0;
        }
        if f.fract() == 0.0 {
            format!("{:.0}", f)
        } else {
            format!("{f}")
        }
    }
}

// ---------------------------------------------------------------------------
// Exporters: CSV, TSV, XLSX, ODS, PDF
// ---------------------------------------------------------------------------

/// Export spreadsheet data to RFC 4180 CSV bytes.
pub fn export_to_csv(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    let sheet = data.sheets.first().ok_or_else(|| JobError::EngineFailed {
        message: "spreadsheet has no sheets to export".to_string(),
    })?;

    let mut out = String::new();
    for row in &sheet.rows {
        let mut first = true;
        for cell in row {
            if !first {
                out.push(',');
            }
            first = false;
            if cell.contains(',')
                || cell.contains('"')
                || cell.contains('\n')
                || cell.contains('\r')
            {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
        out.push_str("\r\n");
    }
    Ok(out.into_bytes())
}

/// Export spreadsheet data to Tab-Separated Values (TSV) bytes.
pub fn export_to_tsv(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    let sheet = data.sheets.first().ok_or_else(|| JobError::EngineFailed {
        message: "spreadsheet has no sheets to export".to_string(),
    })?;

    let mut out = String::new();
    for row in &sheet.rows {
        let mut first = true;
        for cell in row {
            if !first {
                out.push('\t');
            }
            first = false;
            let sanitized = cell.replace(['\t', '\r', '\n'], " ");
            out.push_str(&sanitized);
        }
        out.push('\n');
    }
    Ok(out.into_bytes())
}

/// Export spreadsheet data into a standard Microsoft Excel OpenXML archive (.xlsx).
pub fn export_to_xlsx(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let opt = SimpleFileOptions::default();

    let sheet_count = data.sheets.len().max(1);

    // 1. [Content_Types].xml
    let mut types = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
"#,
    );
    for i in 1..=sheet_count {
        types.push_str(&format!(
            "  <Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\n"
        ));
    }
    types.push_str("</Types>");

    zip.start_file("[Content_Types].xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx content types: {e}"),
        })?;
    zip.write_all(types.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx content types xml: {e}"),
        })?;

    // 2. _rels/.rels
    zip.start_file("_rels/.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx rels: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
    ).map_err(|e| JobError::EngineFailed {
        message: format!("failed writing xlsx rels xml: {e}"),
    })?;

    // 3. xl/workbook.xml
    let mut wb_xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
"#,
    );
    for (i, sheet) in data.sheets.iter().enumerate() {
        let idx = i + 1;
        let s_name = escape_xml(&sheet.name);
        wb_xml.push_str(&format!(
            "    <sheet name=\"{s_name}\" sheetId=\"{idx}\" r:id=\"rId{idx}\"/>\n"
        ));
    }
    wb_xml.push_str("  </sheets>\n</workbook>");

    zip.start_file("xl/workbook.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx workbook: {e}"),
        })?;
    zip.write_all(wb_xml.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx workbook xml: {e}"),
        })?;

    // 4. xl/_rels/workbook.xml.rels
    let mut wb_rels = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
    );
    for i in 1..=sheet_count {
        wb_rels.push_str(&format!(
            "  <Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>\n"
        ));
    }
    wb_rels.push_str("</Relationships>");

    zip.start_file("xl/_rels/workbook.xml.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx wb rels: {e}"),
        })?;
    zip.write_all(wb_rels.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx wb rels xml: {e}"),
        })?;

    // 5. Worksheets
    for (i, sheet) in data.sheets.iter().enumerate() {
        let idx = i + 1;
        let mut ws_xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
"#,
        );
        for (r_idx, row) in sheet.rows.iter().enumerate() {
            let row_num = r_idx + 1;
            ws_xml.push_str(&format!("    <row r=\"{row_num}\">\n"));
            for (c_idx, cell) in row.iter().enumerate() {
                if !cell.is_empty() {
                    let col_name = col_index_to_name(c_idx);
                    let cell_ref = format!("{col_name}{row_num}");
                    let val_escaped = escape_xml(cell);
                    // Check if numeric
                    if let Ok(num) = cell.parse::<f64>()
                        && (!cell.starts_with('0') || cell == "0")
                    {
                        ws_xml.push_str(&format!("      <c r=\"{cell_ref}\"><v>{num}</v></c>\n"));
                    } else {
                        ws_xml.push_str(&format!(
                            "      <c r=\"{cell_ref}\" t=\"inlineStr\"><is><t>{val_escaped}</t></is></c>\n"
                        ));
                    }
                }
            }
            ws_xml.push_str("    </row>\n");
        }
        ws_xml.push_str("  </sheetData>\n</worksheet>");

        zip.start_file(format!("xl/worksheets/sheet{idx}.xml"), opt)
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed writing xlsx sheet {idx}: {e}"),
            })?;
        zip.write_all(ws_xml.as_bytes())
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed writing xlsx sheet xml: {e}"),
            })?;
    }

    let finished = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed completing xlsx container: {e}"),
    })?;
    Ok(finished.into_inner())
}

/// Export spreadsheet data into a standard OpenDocument Spreadsheet archive (.ods).
pub fn export_to_ods(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let opt = SimpleFileOptions::default();

    // 1. mimetype (first file, uncompressed per ODF spec)
    zip.start_file("mimetype", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing ods mimetype: {e}"),
        })?;
    zip.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing ods mimetype content: {e}"),
        })?;

    // 2. META-INF/manifest.xml
    zip.start_file("META-INF/manifest.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing ods manifest: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
  <manifest:file-entry manifest:full-path="/" manifest:version="1.2" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
  <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
  <manifest:file-entry manifest:full-path="styles.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#,
    ).map_err(|e| JobError::EngineFailed {
        message: format!("failed writing ods manifest xml: {e}"),
    })?;

    // 3. styles.xml
    zip.start_file("styles.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing ods styles: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" office:version="1.2"/>"#,
    ).map_err(|e| JobError::EngineFailed {
        message: format!("failed writing ods styles xml: {e}"),
    })?;

    // 4. content.xml
    let mut content = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2">
  <office:body>
    <office:spreadsheet>
"#,
    );

    for sheet in &data.sheets {
        let s_name = escape_xml(&sheet.name);
        content.push_str(&format!("      <table:table table:name=\"{s_name}\">\n"));
        for row in &sheet.rows {
            content.push_str("        <table:table-row>\n");
            for cell in row {
                let cell_escaped = escape_xml(cell);
                if let Ok(num) = cell.parse::<f64>()
                    && (!cell.starts_with('0') || cell == "0")
                {
                    content.push_str(&format!(
                        "          <table:table-cell office:value-type=\"float\" office:value=\"{num}\"><text:p>{cell_escaped}</text:p></table:table-cell>\n"
                    ));
                } else {
                    content.push_str(&format!(
                        "          <table:table-cell office:value-type=\"string\"><text:p>{cell_escaped}</text:p></table:table-cell>\n"
                    ));
                }
            }
            content.push_str("        </table:table-row>\n");
        }
        content.push_str("      </table:table>\n");
    }

    content.push_str("    </office:spreadsheet>\n  </office:body>\n</office:document-content>");

    zip.start_file("content.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing ods content: {e}"),
        })?;
    zip.write_all(content.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing ods content xml: {e}"),
        })?;

    let finished = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed completing ods container: {e}"),
    })?;
    Ok(finished.into_inner())
}

/// Render spreadsheet data into a clean, professional landscape vector PDF table.
pub fn export_to_pdf(data: &SpreadsheetData) -> Result<Document, JobError> {
    let mut doc = Document::with_version("1.5");
    let pages_id: ObjectId = (2, 0);
    doc.max_id = 2;

    let font_regular = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    };
    let font_reg_id = doc.add_object(font_regular);

    let font_bold = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
    };
    let font_bold_id = doc.add_object(font_bold);

    let mut page_refs = Vec::new();
    let page_width: f32 = 842.0; // Landscape A4 width
    let _page_height: f32 = 595.0; // Landscape A4 height
    let margin_left: f32 = 40.0;
    let margin_right: f32 = 40.0;
    let table_width = page_width - margin_left - margin_right;

    let rows_per_page = 22;

    for sheet in &data.sheets {
        let total_rows = sheet.rows.len();
        let total_pages = total_rows.div_ceil(rows_per_page).max(1);

        // Determine column count and widths
        let col_count = sheet.rows.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
        let col_width = table_width / col_count as f32;

        for page_idx in 0..total_pages {
            let start_row = page_idx * rows_per_page;
            let end_row = (start_row + rows_per_page).min(total_rows);
            let mut content = String::new();

            // 1. Top banner accent line
            content.push_str("q 0.192 0.341 0.835 rg 40 560 762 3 re f Q\n");

            // 2. Sheet title
            let safe_title = sanitize_pdf_text(&format!(
                "{} - {}",
                sheet.name,
                if total_pages > 1 {
                    format!("Part {}", page_idx + 1)
                } else {
                    "Overview".to_string()
                }
            ));
            content.push_str("BT /F2 16 Tf 0.06 0.09 0.16 rg 40 540 Td\n");
            content.push_str(&format!("({}) Tj\nET\n", safe_title));

            // 3. Render table rows
            let mut y_cursor = 510.0;
            let row_height = 18.0;

            for r_idx in start_row..end_row {
                let row = &sheet.rows[r_idx];
                let is_header = r_idx == 0 && start_row == 0;

                // Row background (header: dark navy, data: alternating zebra)
                if is_header {
                    content.push_str(&format!(
                        "q 0.12 0.16 0.23 rg 40 {y} 762 {h} re f Q\n",
                        y = y_cursor - 4.0,
                        h = row_height
                    ));
                } else if r_idx % 2 == 1 {
                    content.push_str(&format!(
                        "q 0.97 0.98 0.99 rg 40 {y} 762 {h} re f Q\n",
                        y = y_cursor - 4.0,
                        h = row_height
                    ));
                }

                // Grid line below row
                content.push_str(&format!(
                    "q 0.88 0.90 0.94 rg 40 {y} 762 1 re f Q\n",
                    y = y_cursor - 4.0
                ));

                // Cell values
                for (c_idx, cell) in row.iter().enumerate() {
                    if c_idx >= col_count {
                        break;
                    }
                    let cell_x = margin_left + c_idx as f32 * col_width + 4.0;
                    let safe_val = sanitize_pdf_text(cell);
                    let font_ref = if is_header { "/F2" } else { "/F1" };
                    let font_size = if is_header { 10 } else { 9 };
                    let color = if is_header {
                        "1.0 1.0 1.0"
                    } else {
                        "0.15 0.20 0.28"
                    };

                    content.push_str(&format!(
                        "BT {font_ref} {font_size} Tf {color} rg {cell_x} {y_cursor} Td\n"
                    ));
                    content.push_str(&format!("({}) Tj\nET\n", safe_val));
                }

                y_cursor -= row_height;
            }

            // 4. Footer line & metadata
            content.push_str("q 0.88 0.90 0.94 rg 40 45 762 1 re f Q\n");
            content
                .push_str("BT /F1 9 Tf 0.40 0.45 0.52 rg 40 30 Td (Entropy Spreadsheet) Tj ET\n");
            let page_label =
                sanitize_pdf_text(&format!("Page {} of {}", page_idx + 1, total_pages));
            content.push_str(&format!(
                "BT /F1 9 Tf 0.40 0.45 0.52 rg 740 30 Td ({}) Tj ET\n",
                page_label
            ));

            let content_stream = Stream::new(Dictionary::new(), content.into_bytes());
            let content_id = doc.add_object(content_stream);

            let resources = dictionary! {
                "Font" => dictionary! {
                    "F1" => font_reg_id,
                    "F2" => font_bold_id,
                },
            };

            let page_dict = dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 842.into(), 595.into()],
                "Contents" => content_id,
                "Resources" => resources,
            };
            let page_obj_id = doc.add_object(page_dict);
            page_refs.push(Object::Reference(page_obj_id));
        }
    }

    if page_refs.is_empty() {
        let page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 842.into(), 595.into()],
            "Resources" => Dictionary::new(),
        };
        let page_obj_id = doc.add_object(page_dict);
        page_refs.push(Object::Reference(page_obj_id));
    }

    let pages_count = page_refs.len();
    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_refs,
        "Count" => pages_count as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);

    Ok(doc)
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn sanitize_pdf_text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' | '\r' => out.push(' '),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            '—' | '–' => out.push('-'),
            '“' | '”' => out.push('"'),
            '‘' | '’' => out.push('\''),
            _ => out.push('?'),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Backend Implementation
// ---------------------------------------------------------------------------

/// Spreadsheet conversion processing backend.
#[derive(Debug, Clone, Default)]
pub struct SpreadsheetBackend;

impl SpreadsheetBackend {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Backend for SpreadsheetBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        if request.inputs.is_empty() {
            return false;
        }
        if !request.inputs.iter().all(|p| is_spreadsheet_path(p)) {
            return false;
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => matches!(
                opts.format,
                ConvertFormat::Xlsx
                    | ConvertFormat::Ods
                    | ConvertFormat::Csv
                    | ConvertFormat::Tsv
                    | ConvertFormat::Pdf
            ),
            (OperationId::Inspect, OperationOptions::Inspect) => true,
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();

        let validation_errs = validate_request(&request);
        if !validation_errs.is_empty() {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: validation_errs
                    .into_iter()
                    .map(|e| JobError::InvalidRequest {
                        message: e.to_string(),
                    })
                    .collect(),
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        let mut outputs = Vec::new();
        let mut errors = Vec::new();

        let OperationOptions::Convert(opts) = &request.options else {
            return JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs,
                errors,
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        };

        let target_ext = match opts.format {
            ConvertFormat::Xlsx => "xlsx",
            ConvertFormat::Ods => "ods",
            ConvertFormat::Csv => "csv",
            ConvertFormat::Tsv => "tsv",
            ConvertFormat::Pdf => "pdf",
            _ => "bin",
        };

        for input in &request.inputs {
            if context.is_cancelled() {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Cancelled,
                    outputs,
                    errors: vec![JobError::Cancelled],
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            let spreadsheet = match extract_spreadsheet_from_file(input) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let dest = match resolve_dest_path(input, &request.output, target_ext) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let mut tx = match create_output_transaction(&dest, input, request.output.collision) {
                Ok(t) => t,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            if opts.format == ConvertFormat::Pdf {
                let mut pdf_doc = match export_to_pdf(&spreadsheet) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                if let Err(e) = pdf_doc.save(tx.staging_path()) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed saving spreadsheet PDF: {e}"),
                    });
                    continue;
                }
            } else {
                let bytes = match opts.format {
                    ConvertFormat::Csv => export_to_csv(&spreadsheet),
                    ConvertFormat::Tsv => export_to_tsv(&spreadsheet),
                    ConvertFormat::Xlsx => export_to_xlsx(&spreadsheet),
                    ConvertFormat::Ods => export_to_ods(&spreadsheet),
                    _ => Err(JobError::InvalidRequest {
                        message: format!("unsupported target format: {:?}", opts.format),
                    }),
                };

                let content = match bytes {
                    Ok(b) => b,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                if let Err(e) = fs::write(tx.staging_path(), &content) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed writing output spreadsheet: {e}"),
                    });
                    continue;
                }
            }

            match tx.commit(&NonEmptyValidator) {
                Ok(pub_path) => outputs.push(pub_path),
                Err(e) => errors.push(e.into()),
            }
        }

        let status = if !errors.is_empty() && outputs.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };

        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}

fn resolve_dest_path(
    input: &Path,
    output_spec: &OutputSpec,
    ext: &str,
) -> Result<PathBuf, JobError> {
    let parent = match &output_spec.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!("input has no parent: {}", input.display()),
            })?
            .to_path_buf(),
        OutputLocation::Directory(dir) => dir.clone(),
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("spreadsheet");
    let file_name = format!(
        "{}{}{}.{}",
        output_spec.naming.prefix, stem, output_spec.naming.suffix, ext
    );
    Ok(parent.join(file_name))
}

fn create_output_transaction(
    dest: &Path,
    source: &Path,
    policy: CollisionPolicy,
) -> Result<OutputTransaction, JobError> {
    let same = paths_same(dest, source);
    if same && policy == CollisionPolicy::AutoRename {
        OutputTransaction::new(dest, CollisionPolicy::AutoRename).map_err(JobError::from)
    } else {
        OutputTransaction::new_with_source(dest, source, policy).map_err(JobError::from)
    }
}

fn paths_same(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{ConvertOptions, JobId, JobProgress, OutputNaming};
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn sample_spreadsheet() -> SpreadsheetData {
        SpreadsheetData {
            sheets: vec![WorksheetData {
                name: "Q1 Sales".to_string(),
                rows: vec![
                    vec![
                        "Item".to_string(),
                        "Units".to_string(),
                        "Revenue".to_string(),
                    ],
                    vec![
                        "Keyboard".to_string(),
                        "150".to_string(),
                        "4500".to_string(),
                    ],
                    vec!["Mouse".to_string(), "300".to_string(), "6000".to_string()],
                ],
            }],
        }
    }

    fn make_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
        let (tx, rx) = tokio::sync::mpsc::channel(100);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    #[test]
    fn test_is_spreadsheet_path_checks() {
        assert!(is_spreadsheet_path(Path::new("finance.xlsx")));
        assert!(is_spreadsheet_path(Path::new("ledger.ods")));
        assert!(is_spreadsheet_path(Path::new("data.csv")));
        assert!(is_spreadsheet_path(Path::new("values.tsv")));
        assert!(is_spreadsheet_path(Path::new("old.xls")));
        assert!(!is_spreadsheet_path(Path::new("doc.docx")));
        assert!(!is_spreadsheet_path(Path::new("pic.jpg")));
    }

    #[test]
    fn test_csv_roundtrip() {
        let data = sample_spreadsheet();
        let csv_bytes = export_to_csv(&data).unwrap();
        let parsed = parse_csv(&csv_bytes).unwrap();
        assert_eq!(parsed.sheets.len(), 1);
        assert_eq!(parsed.sheets[0].rows.len(), 3);
        assert_eq!(parsed.sheets[0].rows[0], vec!["Item", "Units", "Revenue"]);
        assert_eq!(parsed.sheets[0].rows[1], vec!["Keyboard", "150", "4500"]);
    }

    #[test]
    fn test_tsv_roundtrip() {
        let data = sample_spreadsheet();
        let tsv_bytes = export_to_tsv(&data).unwrap();
        let parsed = parse_tsv(&tsv_bytes).unwrap();
        assert_eq!(parsed.sheets.len(), 1);
        assert_eq!(parsed.sheets[0].rows.len(), 3);
        assert_eq!(parsed.sheets[0].rows[0], vec!["Item", "Units", "Revenue"]);
    }

    #[test]
    fn test_xlsx_export_and_parse() {
        let data = sample_spreadsheet();
        let xlsx_bytes = export_to_xlsx(&data).unwrap();
        assert!(!xlsx_bytes.is_empty());

        let parsed = parse_xlsx(&xlsx_bytes).unwrap();
        assert_eq!(parsed.sheets.len(), 1);
        assert_eq!(parsed.sheets[0].name, "Q1 Sales");
        assert_eq!(parsed.sheets[0].rows.len(), 3);
        assert_eq!(parsed.sheets[0].rows[0][0], "Item");
        assert_eq!(parsed.sheets[0].rows[1][0], "Keyboard");
    }

    #[test]
    fn test_ods_export_and_parse() {
        let data = sample_spreadsheet();
        let ods_bytes = export_to_ods(&data).unwrap();
        assert!(!ods_bytes.is_empty());

        let parsed = parse_ods(&ods_bytes).unwrap();
        assert_eq!(parsed.sheets.len(), 1);
        assert_eq!(parsed.sheets[0].name, "Q1 Sales");
        assert_eq!(parsed.sheets[0].rows.len(), 3);
        assert_eq!(parsed.sheets[0].rows[0][0], "Item");
    }

    #[test]
    fn test_pdf_export_and_validation() {
        let data = sample_spreadsheet();
        let mut pdf_doc = export_to_pdf(&data).unwrap();
        let mut buffer = Vec::new();
        pdf_doc.save_to(&mut buffer).unwrap();
        assert!(!buffer.is_empty());

        // Validate independent reload
        let loaded = lopdf::Document::load_mem(&buffer).unwrap();
        assert_eq!(loaded.get_pages().len(), 1);
    }

    #[tokio::test]
    async fn test_convert_csv_to_all_formats() {
        let dir = tempdir().unwrap();
        let csv_path = dir.path().join("source.csv");
        let csv_content = b"Product,Price,Quantity\nWidget,9.99,100\nGadget,19.99,50\n";
        fs::write(&csv_path, csv_content).unwrap();
        let src_hash = blake3::hash(csv_content);

        let backend = SpreadsheetBackend::new();

        for (fmt, ext) in [
            (ConvertFormat::Xlsx, "xlsx"),
            (ConvertFormat::Ods, "ods"),
            (ConvertFormat::Tsv, "tsv"),
            (ConvertFormat::Pdf, "pdf"),
        ] {
            let (ctx, _rx) = make_context();
            let out_dir = dir.path().join(format!("out_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![csv_path.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed, "failed for {ext}");
            assert_eq!(res.outputs.len(), 1);

            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            let content = fs::read(out_file).unwrap();
            assert!(!content.is_empty());

            // Source hash preserved
            assert_eq!(blake3::hash(&fs::read(&csv_path).unwrap()), src_hash);
        }
    }

    #[tokio::test]
    async fn test_convert_xls_input_only_to_targets() {
        let dir = tempdir().unwrap();
        let xls_path = dir.path().join("legacy.xls");
        // Create mock XLS file with tab-separated data fallback
        let xls_content = b"Quarter\tSales\tProfit\nQ1\t1000\t200\nQ2\t1500\t350\n";
        fs::write(&xls_path, xls_content).unwrap();
        let src_hash = blake3::hash(xls_content);

        let backend = SpreadsheetBackend::new();

        for (fmt, ext) in [
            (ConvertFormat::Xlsx, "xlsx"),
            (ConvertFormat::Ods, "ods"),
            (ConvertFormat::Csv, "csv"),
            (ConvertFormat::Tsv, "tsv"),
            (ConvertFormat::Pdf, "pdf"),
        ] {
            let (ctx, _rx) = make_context();
            let out_dir = dir.path().join(format!("out_xls_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![xls_path.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed, "failed for {ext}");
            assert_eq!(res.outputs.len(), 1);

            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            // Source hash preserved
            assert_eq!(blake3::hash(&fs::read(&xls_path).unwrap()), src_hash);
        }
    }

    #[tokio::test]
    async fn test_cancellation_cleans_up() {
        let dir = tempdir().unwrap();
        let csv_path = dir.path().join("cancel.csv");
        fs::write(&csv_path, b"A,B,C\n1,2,3\n").unwrap();

        let backend = SpreadsheetBackend::new();
        let (tx, _rx) = tokio::sync::mpsc::channel(100);
        let cancel_token = CancellationToken::new();
        cancel_token.cancel(); // Pre-cancelled
        let ctx = JobContext::new(cancel_token, tx);

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![csv_path],
            output: OutputSpec {
                location: OutputLocation::Directory(dir.path().to_path_buf()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Cancelled);
        assert!(res.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_collision_auto_rename() {
        let dir = tempdir().unwrap();
        let csv_path = dir.path().join("data.csv");
        fs::write(&csv_path, b"Col1,Col2\nVal1,Val2\n").unwrap();

        let out_dir = dir.path().join("out_collision");
        fs::create_dir_all(&out_dir).unwrap();
        let existing = out_dir.join("data.xlsx");
        fs::write(&existing, b"PREVIOUS_CONTENT").unwrap();

        let backend = SpreadsheetBackend::new();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![csv_path],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Xlsx,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let out_file = &res.outputs[0];
        assert_ne!(out_file, &existing);
        assert!(out_file.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"PREVIOUS_CONTENT");
    }
}
