// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded, local workbook conversion. XLS is input-only. Values are typed and
//! coordinates remain sparse; limits are errors, never silent truncation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use calamine::{Data, Reader, Xls};
use chrono::{Duration, NaiveDate};
use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobRequest, JobResult, JobStatus, OperationOptions,
    OutputLocation, OutputSpec, validate_request,
};
use lopdf::Document;
use roxmltree::{Document as Xml, Node};
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::archive::{ArchiveError, ArchiveLimits, preflight_zip};
use crate::output::{NonEmptyValidator, OutputTransaction, OutputValidator};
use crate::scheduler::{Backend, JobContext};

const MAX_INPUT: usize = 32 * 1024 * 1024;
const MAX_MEMBER: usize = 16 * 1024 * 1024;
const MAX_EXPANDED: usize = 64 * 1024 * 1024;
const MAX_TEXT: usize = 16 * 1024 * 1024;
const MAX_CELLS: usize = 1_000_000;
const MAX_SHEETS: usize = 256;
const MAX_ROWS: u32 = 1_048_576;
const MAX_COLS: u32 = 16_384;
const MAIN_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const STRICT_NS: &str = "http://purl.oclc.org/ooxml/spreadsheetml/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const STRICT_REL_NS: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";
const PACKAGE_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_NS: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
const TABLE_NS: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
const TEXT_NS: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellValue {
    String(String),
    Number {
        raw: String,
        display: String,
        format: Option<NumberFormat>,
    },
    Boolean(bool),
    Date(String),
    Error(String),
}

impl CellValue {
    fn text(&self) -> &str {
        match self {
            Self::String(s) | Self::Date(s) | Self::Error(s) => s,
            Self::Number { display, .. } => display,
            Self::Boolean(true) => "TRUE",
            Self::Boolean(false) => "FALSE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NumberFormat {
    pub id: u32,
    pub code: String,
    pub date1904: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpreadsheetData {
    pub sheets: Vec<WorksheetData>,
}

/// Zero-based coordinates and explicit extents retain empty rows/columns without
/// allocating a dense rectangle (including ODS repeated empty regions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorksheetData {
    pub name: String,
    pub cells: BTreeMap<(u32, u32), CellValue>,
    pub row_count: u32,
    pub column_count: u32,
}

impl WorksheetData {
    fn new(name: String) -> Self {
        Self {
            name,
            cells: BTreeMap::new(),
            row_count: 0,
            column_count: 0,
        }
    }

    fn extent(&mut self, rows: u32, columns: u32) -> Result<(), JobError> {
        if rows > MAX_ROWS || columns > MAX_COLS {
            return Err(failed("workbook coordinates exceed format limits"));
        }
        self.row_count = self.row_count.max(rows);
        self.column_count = self.column_count.max(columns);
        Ok(())
    }

    fn insert(
        &mut self,
        row: u32,
        col: u32,
        value: CellValue,
        budget: &mut Budget<'_>,
    ) -> Result<(), JobError> {
        self.extent(
            row.checked_add(1).ok_or_else(|| failed("row overflow"))?,
            col.checked_add(1)
                .ok_or_else(|| failed("column overflow"))?,
        )?;
        budget.cell(&value)?;
        if self.cells.insert((row, col), value).is_some() {
            return Err(failed("duplicate workbook cell coordinate"));
        }
        Ok(())
    }
}

fn failed(message: impl Into<String>) -> JobError {
    JobError::EngineFailed {
        message: message.into(),
    }
}

#[derive(Clone, Copy)]
struct Control<'a>(Option<&'a JobContext>);
impl Control<'_> {
    fn check(self) -> Result<(), JobError> {
        if self.0.is_some_and(JobContext::is_cancelled) {
            Err(JobError::Cancelled)
        } else {
            Ok(())
        }
    }
}

struct Budget<'a> {
    control: Control<'a>,
    cells: usize,
    remaining_text: usize,
}
impl<'a> Budget<'a> {
    fn new(control: Control<'a>) -> Self {
        Self {
            control,
            cells: 0,
            remaining_text: MAX_TEXT,
        }
    }
    fn text(&mut self, size: usize) -> Result<(), JobError> {
        self.control.check()?;
        self.remaining_text = self
            .remaining_text
            .checked_sub(size)
            .ok_or_else(|| failed("workbook exceeds text budget"))?;
        Ok(())
    }
    fn cell(&mut self, value: &CellValue) -> Result<(), JobError> {
        self.cells += 1;
        if self.cells > MAX_CELLS {
            return Err(failed("workbook exceeds cell budget"));
        }
        self.text(
            value.text().len()
                + match value {
                    CellValue::Number { raw, .. } => raw.len(),
                    _ => 0,
                },
        )
    }
}

pub fn is_spreadsheet_path(path: &Path) -> bool {
    if path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "xlsx" | "xlsm" | "xltx" | "ods" | "ots" | "csv" | "tsv" | "tab" | "xls" | "xlt"
        )
    }) {
        return true;
    }
    detect_file(path).is_ok_and(|d| d.kind == FileKind::Spreadsheet)
}

fn bounded_read(
    mut reader: impl Read,
    limit: usize,
    control: Control<'_>,
) -> Result<Vec<u8>, JobError> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        control.check()?;
        let count = reader
            .read(&mut chunk)
            .map_err(|e| failed(format!("reading workbook: {e}")))?;
        if count == 0 {
            return Ok(out);
        }
        if count > limit.saturating_sub(out.len()) {
            return Err(failed("workbook byte budget exceeded"));
        }
        out.extend_from_slice(&chunk[..count]);
    }
}

pub fn extract_spreadsheet_from_file(path: &Path) -> Result<SpreadsheetData, JobError> {
    extract_with(path, Control(None))
}
fn extract_with(path: &Path, control: Control<'_>) -> Result<SpreadsheetData, JobError> {
    let file =
        fs::File::open(path).map_err(|e| failed(format!("opening {}: {e}", path.display())))?;
    let metadata = file.metadata().map_err(|e| failed(e.to_string()))?;
    if !metadata.is_file() || metadata.len() > MAX_INPUT as u64 {
        return Err(failed("workbook input must be a bounded regular file"));
    }
    let bytes = bounded_read(file, MAX_INPUT, control)?;
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "csv" => parse_delimited(&bytes, b',', control),
        "tsv" | "tab" => parse_delimited(&bytes, b'\t', control),
        "xlsx" | "xlsm" | "xltx" => parse_xlsx_with(&bytes, control),
        "ods" | "ots" => parse_ods_with(&bytes, control),
        "xls" | "xlt" => parse_xls_with(&bytes, control),
        _ if bytes.starts_with(b"PK") => {
            let parts = zip_parts(&bytes, control)?;
            if parts.contains_key("content.xml") {
                parse_ods_with(&bytes, control)
            } else {
                parse_xlsx_with(&bytes, control)
            }
        }
        _ if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) => parse_xls_with(&bytes, control),
        _ => Err(failed("unrecognized workbook format")),
    }
}

pub fn parse_csv(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    parse_delimited(bytes, b',', Control(None))
}
pub fn parse_tsv(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    parse_delimited(bytes, b'\t', Control(None))
}

fn parse_delimited(
    bytes: &[u8],
    delimiter: u8,
    control: Control<'_>,
) -> Result<SpreadsheetData, JobError> {
    if bytes.len() > MAX_INPUT {
        return Err(failed("delimited workbook exceeds input budget"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| failed(format!("invalid UTF-8 workbook: {e}")))?
        .trim_start_matches('\u{feff}');
    let mut sheet = WorksheetData::new("Sheet1".into());
    let mut budget = Budget::new(control);
    let mut chars = text.chars().peekable();
    let mut value = String::new();
    let (mut row, mut col) = (0, 0);
    let (mut quoted, mut closed, mut pending) = (false, false, false);
    while let Some(ch) = chars.next() {
        control.check()?;
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    value.push('"');
                } else {
                    quoted = false;
                    closed = true;
                }
            } else {
                value.push(ch);
            }
        } else if ch == char::from(delimiter) || ch == '\r' || ch == '\n' {
            sheet.insert(
                row,
                col,
                CellValue::String(std::mem::take(&mut value)),
                &mut budget,
            )?;
            closed = false;
            if ch == char::from(delimiter) {
                col += 1;
                pending = true;
            } else {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row += 1;
                col = 0;
                pending = false;
            }
        } else if ch == '"' && value.is_empty() && !closed {
            quoted = true;
            pending = true;
        } else {
            if closed || ch == '"' {
                return Err(failed("malformed quoted delimited field"));
            }
            value.push(ch);
            pending = true;
        }
    }
    if quoted {
        return Err(failed("unterminated quoted delimited field"));
    }
    if pending {
        sheet.insert(row, col, CellValue::String(value), &mut budget)?;
    }
    Ok(SpreadsheetData {
        sheets: vec![sheet],
    })
}

/// Read every ZIP member through a bounded reader so CRC errors, actual expanded
/// bytes and unused compressed bombs cannot bypass the workbook's global quota.
fn zip_parts(bytes: &[u8], control: Control<'_>) -> Result<BTreeMap<String, String>, JobError> {
    if bytes.len() > MAX_INPUT {
        return Err(failed("workbook exceeds input budget"));
    }
    let mut reader = Cursor::new(bytes);
    let limits = ArchiveLimits {
        max_files: 4096,
        ..ArchiveLimits::default()
    };
    preflight_zip(&mut reader, &limits, control.0.map(|ctx| &ctx.cancellation)).map_err(
        |e| match e {
            ArchiveError::Cancelled => JobError::Cancelled,
            e => failed(format!("invalid workbook ZIP: {e}")),
        },
    )?;
    reader
        .rewind()
        .map_err(|e| failed(format!("reading workbook ZIP: {e}")))?;
    let mut zip =
        zip::ZipArchive::new(reader).map_err(|e| failed(format!("invalid workbook ZIP: {e}")))?;
    if zip.len() as u64 > limits.max_files {
        return Err(failed("workbook has too many ZIP members"));
    }
    let mut names = BTreeSet::new();
    let mut parts = BTreeMap::new();
    let mut total = 0usize;
    for i in 0..zip.len() {
        control.check()?;
        let file = zip
            .by_index(i)
            .map_err(|e| failed(format!("reading workbook member: {e}")))?;
        let name = file
            .name()
            .map_err(|e| failed(format!("reading workbook member name: {e}")))?
            .to_string();
        if !names.insert(name.clone()) {
            return Err(failed("duplicate workbook ZIP member"));
        }
        if file.size() > MAX_MEMBER as u64 {
            return Err(failed("workbook member exceeds byte budget"));
        }
        let data = bounded_read(file, MAX_MEMBER.min(MAX_EXPANDED - total), control)?;
        total += data.len();
        if name.ends_with(".xml") || name.ends_with(".rels") {
            parts.insert(
                name,
                String::from_utf8(data)
                    .map_err(|e| failed(format!("invalid workbook XML encoding: {e}")))?,
            );
        }
    }
    Ok(parts)
}
fn xml(text: &str) -> Result<Xml<'_>, JobError> {
    let document = Xml::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 250_000,
        },
    )
    .map_err(|e| failed(format!("invalid workbook XML: {e}")))?;
    for node in document.descendants() {
        if node.ancestors().count() > 256 {
            return Err(failed("workbook XML nesting exceeds limit"));
        }
    }
    Ok(document)
}
fn required<'a>(parts: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str, JobError> {
    parts
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| failed(format!("missing workbook part: {name}")))
}
fn is_main(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && matches!(node.tag_name().namespace(), Some(MAIN_NS | STRICT_NS))
}
fn is_ns(node: Node<'_, '_>, ns: &str, name: &str) -> bool {
    node.has_tag_name((ns, name))
}
fn attr<'a>(node: Node<'a, '_>, ns: &str, name: &str) -> Option<&'a str> {
    node.attribute((ns, name))
}
fn positive(value: Option<&str>, default: u32, max: u32) -> Result<u32, JobError> {
    let value = match value {
        Some(s) => s
            .parse::<u32>()
            .map_err(|_| failed("invalid workbook index/repetition"))?,
        None => default,
    };
    if value == 0 || value > max {
        return Err(failed("workbook index/repetition exceeds limits"));
    }
    Ok(value)
}
fn cell_ref(reference: &str) -> Result<(u32, u32), JobError> {
    let split = reference
        .bytes()
        .take_while(u8::is_ascii_alphabetic)
        .count();
    if split == 0 || split == reference.len() {
        return Err(failed("invalid XLSX cell reference"));
    }
    let mut column = 0u32;
    for ch in reference[..split].bytes() {
        column = column
            .checked_mul(26)
            .and_then(|v| v.checked_add(u32::from(ch.to_ascii_uppercase() - b'A' + 1)))
            .ok_or_else(|| failed("column overflow"))?;
        if column > MAX_COLS {
            return Err(failed("XLSX column exceeds limit"));
        }
    }
    let row = positive(Some(&reference[split..]), 1, MAX_ROWS)?;
    Ok((row - 1, column - 1))
}
fn col_name(mut column: u32) -> String {
    let mut name = Vec::new();
    loop {
        name.push(b'A' + (column % 26) as u8);
        if column < 26 {
            break;
        }
        column = column / 26 - 1;
    }
    name.reverse();
    String::from_utf8(name).expect("ASCII column name")
}

#[derive(Clone)]
struct Relationship {
    target: String,
    kind: String,
    external: bool,
}
fn part_target(base: &str, target: &str) -> Result<String, JobError> {
    // OPC targets are URI paths; decode percent escapes before normalization.
    let mut decoded = Vec::new();
    let mut input = target.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let h = input
                .next()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or_else(|| failed("invalid part URI"))?;
            let l = input
                .next()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or_else(|| failed("invalid part URI"))?;
            decoded.push((h * 16 + l) as u8);
        } else {
            decoded.push(byte);
        }
    }
    let target = String::from_utf8(decoded).map_err(|_| failed("invalid part URI encoding"))?;
    if target.contains(['\\', ':', '?', '#', '\0']) {
        return Err(failed("invalid internal workbook relationship"));
    }
    let mut components: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        base.rsplit_once('/')
            .map_or(Vec::new(), |(parent, _)| parent.split('/').collect())
    };
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                if components.pop().is_none() {
                    return Err(failed("workbook relationship escapes package"));
                }
            }
            _ => components.push(component),
        }
    }
    if components.is_empty() {
        return Err(failed("empty workbook relationship target"));
    }
    Ok(components.join("/"))
}
fn relationships(
    parts: &BTreeMap<String, String>,
    base: &str,
) -> Result<BTreeMap<String, Relationship>, JobError> {
    let relpath = if base.is_empty() {
        "_rels/.rels".into()
    } else {
        let (dir, name) = base.rsplit_once('/').unwrap_or(("", base));
        format!(
            "{}{sep}_rels/{name}.rels",
            dir,
            sep = if dir.is_empty() { "" } else { "/" }
        )
    };
    let doc = xml(required(parts, &relpath)?)?;
    if !is_ns(doc.root_element(), PACKAGE_NS, "Relationships") {
        return Err(failed("invalid relationships namespace/root"));
    }
    let mut out = BTreeMap::new();
    for node in doc.root_element().children().filter(|n| n.is_element()) {
        if !is_ns(node, PACKAGE_NS, "Relationship") {
            return Err(failed("invalid relationship element"));
        }
        let id = node
            .attribute("Id")
            .ok_or_else(|| failed("relationship missing ID"))?;
        let external = node.attribute("TargetMode") == Some("External");
        let target = node
            .attribute("Target")
            .ok_or_else(|| failed("relationship missing target"))?;
        let kind = node
            .attribute("Type")
            .ok_or_else(|| failed("relationship missing type"))?
            .to_string();
        let target = if external {
            target.into()
        } else {
            part_target(base, target)?
        };
        if out
            .insert(
                id.into(),
                Relationship {
                    target,
                    kind,
                    external,
                },
            )
            .is_some()
        {
            return Err(failed("duplicate relationship ID"));
        }
    }
    Ok(out)
}
fn rich_text(node: Node<'_, '_>) -> String {
    node.descendants()
        .filter(|n| is_main(*n, "t") && !n.ancestors().any(|p| is_main(p, "rPh")))
        .flat_map(|n| {
            n.children()
                .filter_map(|c| c.text().filter(|_| c.is_text()))
        })
        .collect()
}

pub fn parse_xlsx(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    parse_xlsx_with(bytes, Control(None))
}
fn parse_xlsx_with(bytes: &[u8], control: Control<'_>) -> Result<SpreadsheetData, JobError> {
    parse_xlsx_budgeted(bytes, Budget::new(control))
}

fn parse_xlsx_budgeted(bytes: &[u8], mut budget: Budget<'_>) -> Result<SpreadsheetData, JobError> {
    let control = budget.control;
    let parts = zip_parts(bytes, control)?;
    let root_rels = relationships(&parts, "")?;
    let roots: Vec<_> = root_rels
        .values()
        .filter(|r| r.kind.ends_with("/officeDocument"))
        .collect();
    if roots.len() != 1 || roots[0].external {
        return Err(failed("missing/ambiguous internal workbook relationship"));
    }
    let workbook = &roots[0].target;
    let doc = xml(required(&parts, workbook)?)?;
    if !is_main(doc.root_element(), "workbook") {
        return Err(failed("invalid XLSX workbook root/namespace"));
    }
    let rels = relationships(&parts, workbook)?;
    let mut strings = Vec::new();
    let shared_rels: Vec<_> = rels
        .values()
        .filter(|r| r.kind.ends_with("/sharedStrings"))
        .collect();
    if shared_rels.len() > 1 {
        return Err(failed("multiple shared-string relationships"));
    }
    for rel in shared_rels {
        if rel.external {
            return Err(failed("invalid shared-string relationship"));
        }
        let shared = xml(required(&parts, &rel.target)?)?;
        if !is_main(shared.root_element(), "sst") {
            return Err(failed("invalid shared-string root"));
        }
        for item in shared
            .root_element()
            .children()
            .filter(|n| is_main(*n, "si"))
        {
            if strings.len() >= MAX_CELLS {
                return Err(failed("shared-string count exceeds limit"));
            }
            let value = rich_text(item);
            budget.text(value.len())?;
            strings.push(value);
        }
    }
    let mut formats = Vec::new();
    let style_rels: Vec<_> = rels
        .values()
        .filter(|r| r.kind.ends_with("/styles"))
        .collect();
    if style_rels.len() > 1 {
        return Err(failed("multiple styles relationships"));
    }
    for rel in style_rels {
        if rel.external {
            return Err(failed("invalid styles relationship"));
        }
        let styles = xml(required(&parts, &rel.target)?)?;
        if !is_main(styles.root_element(), "styleSheet") {
            return Err(failed("invalid styles root"));
        }
        let mut custom = BTreeMap::new();
        for n in styles.descendants().filter(|n| is_main(*n, "numFmt")) {
            let id = n
                .attribute("numFmtId")
                .ok_or_else(|| failed("number format missing ID"))?
                .parse::<u32>()
                .map_err(|_| failed("invalid number format ID"))?;
            let code = n
                .attribute("formatCode")
                .ok_or_else(|| failed("number format missing code"))?;
            budget.text(code.len())?;
            custom.insert(id, code.to_owned());
        }
        for parent in styles.descendants().filter(|n| is_main(*n, "cellXfs")) {
            for n in parent.children().filter(|n| is_main(*n, "xf")) {
                let id = n
                    .attribute("numFmtId")
                    .unwrap_or("0")
                    .parse::<u32>()
                    .map_err(|_| failed("invalid style number format"))?;
                let code = custom.get(&id).map_or("", String::as_str);
                budget.text(code.len())?;
                formats.push((id, code.to_owned()));
            }
        }
    }
    let date1904 = doc
        .descendants()
        .find(|n| is_main(*n, "workbookPr"))
        .and_then(|n| n.attribute("date1904"))
        .is_some_and(|s| s == "1" || s == "true");
    let mut sheets = Vec::new();
    let mut names = BTreeSet::new();
    for item in doc.descendants().filter(|n| is_main(*n, "sheet")) {
        control.check()?;
        if sheets.len() >= MAX_SHEETS {
            return Err(failed("workbook exceeds sheet limit"));
        }
        let name = item
            .attribute("name")
            .ok_or_else(|| failed("worksheet missing name"))?
            .to_string();
        budget.text(name.len())?;
        if !names.insert(name.clone()) {
            return Err(failed("duplicate worksheet name"));
        }
        let id = attr(item, REL_NS, "id")
            .or_else(|| attr(item, STRICT_REL_NS, "id"))
            .ok_or_else(|| failed("worksheet missing relationship ID"))?;
        let rel = rels
            .get(id)
            .ok_or_else(|| failed("worksheet relationship not found"))?;
        if rel.external || !rel.kind.ends_with("/worksheet") {
            return Err(failed(
                "worksheet relationship must be an internal worksheet",
            ));
        }
        let ws = xml(required(&parts, &rel.target)?)?;
        if !is_main(ws.root_element(), "worksheet") {
            return Err(failed("invalid worksheet root/namespace"));
        }
        let mut sheet = WorksheetData::new(name);
        let mut next_row = 1u32;
        let mut row_positions = BTreeSet::new();
        for parent in ws
            .root_element()
            .children()
            .filter(|n| is_main(*n, "sheetData"))
        {
            for row_node in parent.children().filter(|n| is_main(*n, "row")) {
                let row = positive(row_node.attribute("r"), next_row, MAX_ROWS)? - 1;
                if !row_positions.insert(row) {
                    return Err(failed("duplicate worksheet row"));
                }
                sheet.extent(row + 1, 0)?;
                next_row = row + 2;
                let mut next_col = 0;
                for c in row_node.children().filter(|n| is_main(*n, "c")) {
                    control.check()?;
                    let (cell_row, col) = match c.attribute("r") {
                        Some(r) => cell_ref(r)?,
                        None => (row, next_col),
                    };
                    if cell_row != row {
                        return Err(failed("XLSX cell/row coordinates disagree"));
                    }
                    next_col = col + 1;
                    let raw = c
                        .children()
                        .find(|n| is_main(*n, "v"))
                        .and_then(|n| n.text())
                        .unwrap_or("");
                    let style = c
                        .attribute("s")
                        .map(|s| {
                            s.parse::<usize>()
                                .map_err(|_| failed("invalid cell style index"))
                        })
                        .transpose()?;
                    let format = match style {
                        Some(s) => {
                            Some(formats.get(s).ok_or_else(|| failed("missing cell style"))?)
                        }
                        None => formats.first(),
                    };
                    if raw.is_empty() && c.children().any(|n| is_main(n, "f")) {
                        return Err(failed("formula cell has no cached result"));
                    }
                    let value = match c.attribute("t").unwrap_or("n") {
                        "s" => CellValue::String(
                            strings
                                .get(
                                    raw.parse::<usize>()
                                        .map_err(|_| failed("invalid shared-string index"))?,
                                )
                                .ok_or_else(|| failed("shared-string index out of bounds"))?
                                .clone(),
                        ),
                        "inlineStr" => CellValue::String(rich_text(c)),
                        "str" => CellValue::String(raw.into()),
                        "b" => CellValue::Boolean(match raw {
                            "1" | "true" => true,
                            "0" | "false" => false,
                            _ => return Err(failed("invalid Boolean cell")),
                        }),
                        "e" => CellValue::Error(raw.into()),
                        "d" => CellValue::Date(raw.into()),
                        "n" if raw.is_empty() => CellValue::String(String::new()),
                        "n" => {
                            let number = raw
                                .parse::<f64>()
                                .map_err(|_| failed("invalid numeric cell"))?;
                            if !number.is_finite() {
                                return Err(failed("non-finite numeric cell"));
                            }
                            if let Some((_, code)) = format {
                                budget.text(code.len())?;
                            }
                            let display = format_number(number, raw, format, date1904)?;
                            CellValue::Number {
                                raw: raw.into(),
                                display,
                                format: format.map(|(id, code)| NumberFormat {
                                    id: *id,
                                    code: code.clone(),
                                    date1904,
                                }),
                            }
                        }
                        _ => return Err(failed("unsupported XLSX cell type")),
                    };
                    sheet.insert(row, col, value, &mut budget)?;
                }
            }
        }
        sheets.push(sheet);
    }
    if sheets.is_empty() {
        return Err(failed("workbook has no worksheets"));
    }
    Ok(SpreadsheetData { sheets })
}

fn format_number(
    value: f64,
    raw: &str,
    format: Option<&(u32, String)>,
    date1904: bool,
) -> Result<String, JobError> {
    let Some((id, custom)) = format else {
        return Ok(raw.into());
    };
    let code = custom.to_ascii_lowercase();
    // Ignore quoted/escaped literals when identifying date and time tokens.
    let mut tokens = String::new();
    let (mut quote, mut escape, mut bracket) = (false, false, false);
    for c in code.chars() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' | '_' | '*' => escape = true,
            '"' => quote = !quote,
            '[' => bracket = true,
            ']' => bracket = false,
            _ if !quote && !bracket => tokens.push(c),
            _ => {}
        }
    }
    let date = matches!(*id, 14..=17 | 22 | 27..=36 | 50..=58) || tokens.contains(['y', 'd']);
    let time = matches!(*id, 18..=22 | 45..=47) || tokens.contains(['h', 's']);
    if date || time {
        if value.abs() > 3_000_000.0 {
            return Err(failed("spreadsheet date exceeds supported calendar range"));
        }
        let day = value.floor() as i64;
        let seconds = ((value - value.floor()) * 86400.0).round() as i64;
        let base = if date1904 {
            NaiveDate::from_ymd_opt(1904, 1, 1)
        } else {
            NaiveDate::from_ymd_opt(1899, 12, 31)
        }
        .expect("valid Excel epoch");
        let offset = if !date1904 && day >= 60 { day - 1 } else { day };
        let datetime = base
            .and_hms_opt(0, 0, 0)
            .and_then(|d| d.checked_add_signed(Duration::days(offset)))
            .and_then(|d| d.checked_add_signed(Duration::seconds(seconds)))
            .ok_or_else(|| failed("invalid spreadsheet date"))?;
        let date_text = if !date1904 && day == 60 {
            "1900-02-29".into()
        } else {
            datetime.format("%Y-%m-%d").to_string()
        };
        return Ok(match (date, time) {
            (true, true) => format!("{date_text} {}", datetime.format("%H:%M:%S")),
            (true, false) => date_text,
            _ => datetime.format("%H:%M:%S").to_string(),
        });
    }
    let percent = matches!(*id, 9 | 10) || tokens.contains('%');
    let decimals = match *id {
        1 | 3 | 9 => Some(0),
        2 | 4 | 10 => Some(2),
        _ => tokens
            .split_once('.')
            .map(|(_, tail)| tail.chars().take_while(|c| *c == '0' || *c == '#').count())
            .filter(|n| *n <= 20),
    };
    if let Some(places) = decimals {
        let displayed = format!("{:.*}", places, if percent { value * 100.0 } else { value });
        Ok(if percent {
            format!("{displayed}%")
        } else {
            displayed
        })
    } else {
        Ok(raw.into())
    }
}

pub fn parse_ods(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    parse_ods_with(bytes, Control(None))
}
fn ods_text(node: Node<'_, '_>, out: &mut String, control: Control<'_>) -> Result<(), JobError> {
    for child in node.children() {
        control.check()?;
        if child.is_text() {
            out.push_str(child.text().unwrap_or(""));
        } else if is_ns(child, TEXT_NS, "s") {
            let count = positive(attr(child, TEXT_NS, "c"), 1, MAX_TEXT as u32)? as usize;
            if count > MAX_TEXT.saturating_sub(out.len()) {
                return Err(failed("ODS text exceeds limit"));
            }
            out.extend(std::iter::repeat_n(' ', count));
        } else if is_ns(child, TEXT_NS, "tab") {
            out.push('\t');
        } else if is_ns(child, TEXT_NS, "line-break") {
            out.push('\n');
        } else if child.is_element() {
            ods_text(child, out, control)?;
        }
        if out.len() > MAX_TEXT {
            return Err(failed("ODS text exceeds limit"));
        }
    }
    Ok(())
}
fn parse_ods_with(bytes: &[u8], control: Control<'_>) -> Result<SpreadsheetData, JobError> {
    let parts = zip_parts(bytes, control)?;
    let doc = xml(required(&parts, "content.xml")?)?;
    if !is_ns(doc.root_element(), OFFICE_NS, "document-content") {
        return Err(failed("invalid ODS root/namespace"));
    }
    let spreadsheet = doc
        .descendants()
        .find(|n| is_ns(*n, OFFICE_NS, "spreadsheet"))
        .ok_or_else(|| failed("ODS spreadsheet missing"))?;
    let mut budget = Budget::new(control);
    let mut sheets = Vec::new();
    let mut names = BTreeSet::new();
    for table in spreadsheet
        .children()
        .filter(|n| is_ns(*n, TABLE_NS, "table"))
    {
        if sheets.len() >= MAX_SHEETS {
            return Err(failed("workbook exceeds sheet limit"));
        }
        let name = attr(table, TABLE_NS, "name")
            .ok_or_else(|| failed("ODS sheet missing name"))?
            .to_string();
        budget.text(name.len())?;
        if !names.insert(name.clone()) {
            return Err(failed("duplicate worksheet name"));
        }
        let mut sheet = WorksheetData::new(name);
        let mut row = 0u32;
        // Row groups/header wrappers are permitted, nested tables are not rows of this table.
        for row_node in table.descendants().filter(|n| {
            is_ns(*n, TABLE_NS, "table-row")
                && n.ancestors().skip(1).find(|p| is_ns(*p, TABLE_NS, "table")) == Some(table)
        }) {
            control.check()?;
            let repeated_rows = positive(
                attr(row_node, TABLE_NS, "number-rows-repeated"),
                1,
                MAX_ROWS,
            )?;
            let end_row = row
                .checked_add(repeated_rows)
                .filter(|r| *r <= MAX_ROWS)
                .ok_or_else(|| failed("ODS row repetition exceeds limit"))?;
            let mut column = 0u32;
            for cell in row_node.children().filter(|n| {
                is_ns(*n, TABLE_NS, "table-cell") || is_ns(*n, TABLE_NS, "covered-table-cell")
            }) {
                let repeated_cols =
                    positive(attr(cell, TABLE_NS, "number-columns-repeated"), 1, MAX_COLS)?;
                let end_col = column
                    .checked_add(repeated_cols)
                    .filter(|c| *c <= MAX_COLS)
                    .ok_or_else(|| failed("ODS column repetition exceeds limit"))?;
                let mut text = String::new();
                for (index, paragraph) in cell
                    .children()
                    .filter(|n| is_ns(*n, TEXT_NS, "p"))
                    .enumerate()
                {
                    if index > 0 {
                        text.push('\n');
                    }
                    ods_text(paragraph, &mut text, control)?;
                }
                let value = match attr(cell, OFFICE_NS, "value-type") {
                    Some("string") => Some(CellValue::String(
                        attr(cell, OFFICE_NS, "string-value")
                            .unwrap_or(&text)
                            .to_string(),
                    )),
                    Some("float" | "currency" | "percentage") => {
                        let raw = attr(cell, OFFICE_NS, "value")
                            .ok_or_else(|| failed("ODS numeric cell missing value"))?;
                        let number = raw
                            .parse::<f64>()
                            .map_err(|_| failed("invalid ODS number"))?;
                        if !number.is_finite() {
                            return Err(failed("non-finite ODS number"));
                        }
                        Some(CellValue::Number {
                            raw: raw.into(),
                            display: if text.is_empty() { raw.into() } else { text },
                            format: None,
                        })
                    }
                    Some("boolean") => Some(CellValue::Boolean(
                        match attr(cell, OFFICE_NS, "boolean-value") {
                            Some("true" | "1") => true,
                            Some("false" | "0") => false,
                            _ => return Err(failed("invalid ODS Boolean")),
                        },
                    )),
                    Some("date") => Some(CellValue::Date(
                        attr(cell, OFFICE_NS, "date-value")
                            .ok_or_else(|| failed("ODS date missing value"))?
                            .into(),
                    )),
                    Some("time") => Some(CellValue::String(if text.is_empty() {
                        attr(cell, OFFICE_NS, "time-value")
                            .ok_or_else(|| failed("ODS time missing value"))?
                            .into()
                    } else {
                        text
                    })),
                    Some(other) => {
                        return Err(failed(format!("unsupported ODS value type: {other}")));
                    }
                    None if !text.is_empty() => Some(CellValue::String(text)),
                    None => None,
                };
                if let Some(value) = value {
                    let count = u64::from(repeated_rows) * u64::from(repeated_cols);
                    if count > (MAX_CELLS - budget.cells) as u64 {
                        return Err(failed("ODS repeated cells exceed budget"));
                    }
                    for r in row..end_row {
                        for c in column..end_col {
                            sheet.insert(r, c, value.clone(), &mut budget)?;
                        }
                    }
                }
                column = end_col;
            }
            sheet.extent(end_row, column)?;
            row = end_row;
        }
        sheets.push(sheet);
    }
    if sheets.is_empty() {
        return Err(failed("ODS has no worksheets"));
    }
    Ok(SpreadsheetData { sheets })
}

pub fn parse_xls(bytes: &[u8]) -> Result<SpreadsheetData, JobError> {
    parse_xls_with(bytes, Control(None))
}
fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, JobError> {
    let data = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| failed("truncated BIFF record"))?;
    Ok(u16::from_le_bytes([data[0], data[1]]))
}
fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, JobError> {
    let data = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| failed("truncated BIFF record"))?;
    Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
}

/// Calamine's XLS parser materializes dense ranges and reserves DIMENSIONS/SST
/// counts. Validate those allocations *before* invoking it. CFB normalization
/// below also prevents unrelated streams/header counts from driving its parser.
fn preflight_biff(stream: &[u8], control: Control<'_>) -> Result<(), JobError> {
    if u16_at(stream, 0)? != 0x0809
        || !matches!(u16_at(stream, 4)?, 0x0500 | 0x0600)
        || u16_at(stream, 6)? != 0x0005
    {
        return Err(failed("XLS is not a BIFF5/8 workbook"));
    }
    let mut offset = 0;
    let mut offsets = BTreeSet::new();
    let mut sheets = Vec::new();
    let (mut max_row, mut max_col, mut total_area, mut records, mut sst_count) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut in_sheet = false;
    let mut eof = false;
    while offset < stream.len() {
        control.check()?;
        if stream[offset..].starts_with(&[0, 0, 0, 0]) {
            if stream[offset..].iter().all(|b| *b == 0) {
                break;
            }
            return Err(failed("invalid zero BIFF record"));
        }
        offsets.insert(offset);
        let kind = u16_at(stream, offset)?;
        let length = usize::from(u16_at(stream, offset + 2)?);
        let end = offset
            .checked_add(4 + length)
            .filter(|n| *n <= stream.len())
            .ok_or_else(|| failed("truncated BIFF payload"))?;
        let payload = &stream[offset + 4..end];
        records += 1;
        if records > MAX_CELLS * 2 {
            return Err(failed("XLS record count exceeds budget"));
        }
        match kind {
            0x0809 => {
                if payload.len() < 4 {
                    return Err(failed("invalid BIFF BOF"));
                }
                if in_sheet {
                    return Err(failed("unterminated BIFF worksheet"));
                }
                in_sheet = u16_at(payload, 2)? == 0x0010;
                max_row = 0;
                max_col = 0;
                eof = false;
            }
            0x0085 => {
                if payload.len() < 8 || sheets.len() >= MAX_SHEETS {
                    return Err(failed("invalid/excessive XLS sheets"));
                }
                sheets.push(u32_at(payload, 0)? as usize);
            }
            0x00FC => {
                sst_count = u32_at(payload, 4)? as usize;
                if sst_count > MAX_CELLS {
                    return Err(failed("XLS shared strings exceed limit"));
                }
            }
            0x0200 => {
                let (first_row, last_row, first_col, last_col) = if payload.len() >= 14 {
                    (
                        u32_at(payload, 0)? as usize,
                        u32_at(payload, 4)? as usize,
                        usize::from(u16_at(payload, 8)?),
                        usize::from(u16_at(payload, 10)?),
                    )
                } else if payload.len() >= 10 {
                    (
                        usize::from(u16_at(payload, 0)?),
                        usize::from(u16_at(payload, 2)?),
                        usize::from(u16_at(payload, 4)?),
                        usize::from(u16_at(payload, 6)?),
                    )
                } else {
                    return Err(failed("truncated BIFF dimensions"));
                };
                if first_row > last_row
                    || first_col > last_col
                    || last_row > 65536
                    || last_col > 256
                    || (last_row - first_row)
                        .checked_mul(last_col - first_col)
                        .is_none_or(|n| n > MAX_CELLS)
                {
                    return Err(failed("XLS dimensions exceed allocation budget"));
                }
            }
            0x0203 | 0x0204 | 0x0205 | 0x027E | 0x00FD | 0x00BD | 0x0006 | 0x0201 | 0x00BE => {
                let minimum = match kind {
                    0x0203 => 14,
                    0x0204 | 0x0205 => 8,
                    0x027E | 0x00FD => 10,
                    0x0006 => 22,
                    _ => 6,
                };
                if payload.len() < minimum || !in_sheet {
                    return Err(failed("invalid BIFF cell record"));
                }
                let row = usize::from(u16_at(payload, 0)?);
                let mut col = usize::from(u16_at(payload, 2)?);
                if kind == 0x00BD || kind == 0x00BE {
                    col = usize::from(u16_at(payload, payload.len() - 2)?);
                }
                if col >= 256 {
                    return Err(failed("BIFF column outside XLS limits"));
                }
                max_row = max_row.max(row + 1);
                max_col = max_col.max(col + 1);
                if max_row.checked_mul(max_col).is_none_or(|n| n > MAX_CELLS) {
                    return Err(failed("XLS dense range exceeds allocation budget"));
                }
                if kind == 0x00FD && u32_at(payload, 6)? as usize >= sst_count {
                    return Err(failed("invalid BIFF shared-string index"));
                }
            }
            0x0018 if payload.len() < 14 || usize::from(u16_at(payload, 4)?) > payload.len() => {
                return Err(failed("invalid BIFF defined name"));
            }
            0x0017
                if payload.len() < 2
                    || payload.len() < 2 + usize::from(u16_at(payload, 0)?) * 6 =>
            {
                return Err(failed("invalid BIFF external sheets"));
            }
            0x000A => {
                if in_sheet {
                    total_area = total_area
                        .checked_add(max_row * max_col)
                        .ok_or_else(|| failed("XLS allocation overflow"))?;
                }
                if total_area > MAX_CELLS {
                    return Err(failed("XLS cumulative allocation budget exceeded"));
                }
                in_sheet = false;
                eof = true;
            }
            _ => {}
        }
        offset = end;
    }
    if !eof || in_sheet || sheets.is_empty() {
        return Err(failed("incomplete XLS workbook"));
    }
    for position in sheets {
        if !offsets.contains(&position)
            || u16_at(stream, position)? != 0x0809
            || u16_at(stream, position + 6)? != 0x0010
        {
            return Err(failed("invalid XLS worksheet stream offset"));
        }
    }
    Ok(())
}
fn parse_xls_with(bytes: &[u8], control: Control<'_>) -> Result<SpreadsheetData, JobError> {
    if bytes.len() > MAX_INPUT {
        return Err(failed("XLS input exceeds byte budget"));
    }
    let mut container = cfb::CompoundFile::open(Cursor::new(bytes))
        .map_err(|e| failed(format!("invalid XLS compound file: {e}")))?;
    let workbook = if container.is_stream("/Workbook") {
        "/Workbook"
    } else if container.is_stream("/Book") {
        "/Book"
    } else {
        return Err(failed("XLS compound file has no Workbook stream"));
    };
    let stream = bounded_read(
        container
            .open_stream(workbook)
            .map_err(|e| failed(e.to_string()))?,
        MAX_MEMBER,
        control,
    )?;
    preflight_biff(&stream, control)?;
    let mut normalized =
        cfb::CompoundFile::create(Cursor::new(Vec::new())).map_err(|e| failed(e.to_string()))?;
    normalized
        .create_stream("/Workbook")
        .map_err(|e| failed(e.to_string()))?
        .write_all(&stream)
        .map_err(|e| failed(e.to_string()))?;
    let mut xls = Xls::new(normalized.into_inner())
        .map_err(|e| failed(format!("decoding XLS workbook: {e}")))?;
    let mut budget = Budget::new(control);
    let mut sheets = Vec::new();
    for name in xls.sheet_names() {
        control.check()?;
        budget.text(name.len())?;
        let range = xls
            .worksheet_range(&name)
            .map_err(|e| failed(format!("decoding XLS worksheet {name}: {e}")))?;
        let mut sheet = WorksheetData::new(name);
        if let Some((row, col)) = range.end() {
            sheet.extent(row + 1, col + 1)?;
        }
        if let Some((start_row, start_col)) = range.start() {
            for (r, c, value) in range.used_cells() {
                let value = match value {
                    Data::String(s) => CellValue::String(s.clone()),
                    Data::Int(n) => CellValue::Number {
                        raw: n.to_string(),
                        display: n.to_string(),
                        format: None,
                    },
                    Data::Float(n) if n.is_finite() => CellValue::Number {
                        raw: n.to_string(),
                        display: n.to_string(),
                        format: None,
                    },
                    Data::Bool(b) => CellValue::Boolean(*b),
                    Data::DateTime(d) => CellValue::Date(
                        d.as_datetime()
                            .ok_or_else(|| failed("invalid XLS date"))?
                            .format("%Y-%m-%dT%H:%M:%S")
                            .to_string(),
                    ),
                    Data::DateTimeIso(s) => CellValue::Date(s.clone()),
                    Data::DurationIso(s) => CellValue::String(s.clone()),
                    Data::Error(e) => CellValue::Error(e.to_string()),
                    Data::Empty => continue,
                    _ => return Err(failed("invalid XLS numeric value")),
                };
                sheet.insert(
                    start_row + r as u32,
                    start_col + c as u32,
                    value,
                    &mut budget,
                )?;
            }
        }
        sheets.push(sheet);
    }
    Ok(SpreadsheetData { sheets })
}

fn validate_data(data: &SpreadsheetData, control: Control<'_>) -> Result<(), JobError> {
    if data.sheets.is_empty() || data.sheets.len() > MAX_SHEETS {
        return Err(failed("invalid worksheet count"));
    }
    let mut budget = Budget::new(control);
    for sheet in &data.sheets {
        for text in
            std::iter::once(sheet.name.as_str()).chain(sheet.cells.values().flat_map(|value| {
                let raw = if let CellValue::Number { raw, .. } = value {
                    raw.as_str()
                } else {
                    ""
                };
                [value.text(), raw]
            }))
        {
            if text.chars().any(|c| !matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')) {
                return Err(failed("workbook contains an XML-illegal character"));
            }
        }
        budget.text(sheet.name.len())?;
        if sheet.row_count > MAX_ROWS || sheet.column_count > MAX_COLS {
            return Err(failed("worksheet extents exceed limits"));
        }
        for (&(r, c), value) in &sheet.cells {
            if r >= sheet.row_count || c >= sheet.column_count {
                return Err(failed("cell outside worksheet extents"));
            }
            budget.cell(value)?;
        }
    }
    Ok(())
}
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn append(out: &mut String, text: &str) -> Result<(), JobError> {
    if text.len() > MAX_EXPANDED.saturating_sub(out.len()) {
        return Err(failed("workbook output exceeds byte budget"));
    }
    out.push_str(text);
    Ok(())
}
fn zip_file(
    zip: &mut ZipWriter<Cursor<Vec<u8>>>,
    name: &str,
    contents: &str,
) -> Result<(), JobError> {
    // ODF requires the leading `mimetype` entry stored so readers can sniff the type.
    let options = if name == "mimetype" {
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
    } else {
        SimpleFileOptions::default()
    };
    zip.start_file(name, options)
        .map_err(|e| failed(e.to_string()))?;
    zip.write_all(contents.as_bytes())
        .map_err(|e| failed(e.to_string()))
}

/// Single-sheet workbooks only; use [`export_sheets_to_csv`] for multi-sheet data.
pub fn export_to_csv(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    export_single_delimited(data, ',')
}
/// Single-sheet workbooks only; use [`export_sheets_to_tsv`] for multi-sheet data.
pub fn export_to_tsv(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    export_single_delimited(data, '\t')
}
/// One CSV document per worksheet, paired with its worksheet name.
pub fn export_sheets_to_csv(data: &SpreadsheetData) -> Result<Vec<(String, Vec<u8>)>, JobError> {
    export_delimited(data, ',', Control(None))
}
/// One TSV document per worksheet, paired with its worksheet name.
pub fn export_sheets_to_tsv(data: &SpreadsheetData) -> Result<Vec<(String, Vec<u8>)>, JobError> {
    export_delimited(data, '\t', Control(None))
}
fn export_single_delimited(data: &SpreadsheetData, delimiter: char) -> Result<Vec<u8>, JobError> {
    let mut sheets = export_delimited(data, delimiter, Control(None))?;
    if sheets.len() != 1 {
        return Err(failed(
            "workbook has multiple worksheets; export one delimited file per sheet",
        ));
    }
    Ok(sheets.remove(0).1)
}
/// CSV/TSV hold one table, so every worksheet becomes its own document.
fn export_delimited(
    data: &SpreadsheetData,
    delimiter: char,
    control: Control<'_>,
) -> Result<Vec<(String, Vec<u8>)>, JobError> {
    validate_data(data, control)?;
    let mut total = 0usize;
    let mut documents = Vec::with_capacity(data.sheets.len());
    for sheet in &data.sheets {
        let bytes = export_sheet_delimited(sheet, delimiter, control, TableSource::Spreadsheet)?;
        total = total.saturating_add(bytes.len());
        if total > MAX_EXPANDED {
            return Err(failed("workbook output exceeds byte budget"));
        }
        documents.push((sheet.name.clone(), bytes));
    }
    Ok(documents)
}

#[derive(Clone, Copy)]
enum TableSource {
    Spreadsheet,
    ExtractedText,
}

/// Unlike existing spreadsheets, a table built from document text never
/// contains intentional formulas. Escape those cells only at serialization.
pub(crate) fn export_text_table(
    data: &SpreadsheetData,
    delimiter: char,
) -> Result<Vec<u8>, JobError> {
    let [sheet] = data.sheets.as_slice() else {
        return Err(failed("expected one text table"));
    };
    validate_data(data, Control(None))?;
    export_sheet_delimited(sheet, delimiter, Control(None), TableSource::ExtractedText)
}

fn export_sheet_delimited(
    sheet: &WorksheetData,
    delimiter: char,
    control: Control<'_>,
    source: TableSource,
) -> Result<Vec<u8>, JobError> {
    let mut out = String::new();
    // Iteration is output-bounded even for a sparse sheet with huge extents.
    for row in 0..sheet.row_count {
        control.check()?;
        let width = sheet
            .cells
            .range((row, 0)..=(row, MAX_COLS - 1))
            .next_back()
            .map_or(1, |(&(.., col), _)| col + 1);
        for col in 0..width {
            if col != 0 {
                append(&mut out, &delimiter.to_string())?;
            }
            let text = sheet.cells.get(&(row, col)).map_or("", CellValue::text);
            let escape_formula = matches!(source, TableSource::ExtractedText)
                && text
                    .trim_start_matches([' ', '\u{feff}'])
                    .starts_with(['=', '+', '-', '@', '\t', '\r', '\n']);
            if escape_formula
                || text.contains([delimiter, '"', '\r', '\n'])
                || text.is_empty() && width == 1
            {
                append(&mut out, if escape_formula { "\"'" } else { "\"" })?;
                for part in text.split_inclusive('"') {
                    append(&mut out, part)?;
                    if part.ends_with('"') {
                        append(&mut out, "\"")?;
                    }
                }
                append(&mut out, "\"")?;
            } else {
                append(&mut out, text)?;
            }
        }
        append(&mut out, "\r\n")?;
    }
    Ok(out.into_bytes())
}

const MAX_SHEET_FILE_NAME: usize = 64;
/// Turn worksheet names into unique, path-safe file name fragments.
fn sheet_file_names(names: &[String]) -> Vec<String> {
    let mut used = std::collections::HashSet::new();
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let mut clean: String = name
                .chars()
                .map(|c| {
                    if c.is_control()
                        || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                    {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            while clean.contains("..") {
                clean = clean.replace("..", "_");
            }
            let mut clean: String = clean
                .trim_matches(|c: char| c == '.' || c.is_whitespace())
                .chars()
                .take(MAX_SHEET_FILE_NAME)
                .collect();
            clean = clean
                .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
                .to_owned();
            if clean.is_empty() {
                clean = format!("Sheet{}", index + 1);
            }
            let mut candidate = clean.clone();
            let mut n = 2;
            while !used.insert(candidate.to_lowercase()) {
                candidate = format!("{clean}-{n}");
                n += 1;
            }
            candidate
        })
        .collect()
}

pub fn export_to_xlsx(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    export_xlsx_with(data, Control(None))
}
fn export_xlsx_with(data: &SpreadsheetData, control: Control<'_>) -> Result<Vec<u8>, JobError> {
    validate_data(data, control)?;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut types = String::from(
        "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    );
    let mut workbook = format!("<workbook xmlns=\"{MAIN_NS}\" xmlns:r=\"{REL_NS}\"><sheets>");
    let mut rels = format!("<Relationships xmlns=\"{PACKAGE_NS}\">");
    let mut styles = BTreeMap::new();
    let mut epoch = None;
    for value in data.sheets.iter().flat_map(|s| s.cells.values()) {
        if let CellValue::Number {
            format: Some(format),
            ..
        } = value
        {
            if epoch.is_some_and(|date1904| date1904 != format.date1904) {
                return Err(failed("cannot combine different Excel date systems"));
            }
            epoch = Some(format.date1904);
            if !styles.contains_key(format) {
                let index = styles.len() + 1;
                styles.insert(format.clone(), index);
            }
        }
    }
    if !styles.is_empty() {
        types.push_str("<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>");
        rels.push_str(&format!(
            "<Relationship Id=\"styles\" Type=\"{REL_NS}/styles\" Target=\"styles.xml\"/>"
        ));
        workbook = format!(
            "<workbook xmlns=\"{MAIN_NS}\" xmlns:r=\"{REL_NS}\"><workbookPr date1904=\"{}\"/><sheets>",
            u8::from(epoch.unwrap_or(false))
        );
        let mut style_xml = format!(
            "<styleSheet xmlns=\"{MAIN_NS}\"><numFmts count=\"{}\">",
            styles.keys().filter(|f| !f.code.is_empty()).count()
        );
        for (format, index) in &styles {
            if !format.code.is_empty() {
                append(
                    &mut style_xml,
                    &format!(
                        "<numFmt numFmtId=\"{}\" formatCode=\"{}\"/>",
                        164 + index,
                        escape_xml_attribute(&format.code)
                    ),
                )?;
            }
        }
        append(
            &mut style_xml,
            "</numFmts><fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts><fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills><borders count=\"1\"><border/></borders><cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>",
        )?;
        append(
            &mut style_xml,
            &format!(
                "<cellXfs count=\"{}\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>",
                styles.len() + 1
            ),
        )?;
        let mut ordered: Vec<_> = styles.iter().collect();
        ordered.sort_by_key(|(_, index)| **index);
        for (format, index) in ordered {
            let id = if format.code.is_empty() {
                format.id as usize
            } else {
                164 + index
            };
            append(
                &mut style_xml,
                &format!(
                    "<xf numFmtId=\"{id}\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>"
                ),
            )?;
        }
        append(
            &mut style_xml,
            "</cellXfs><cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>",
        )?;
        zip_file(&mut zip, "xl/styles.xml", &style_xml)?;
    }
    for (index, sheet) in data.sheets.iter().enumerate() {
        control.check()?;
        let id = index + 1;
        types.push_str(&format!("<Override PartName=\"/xl/worksheets/sheet{id}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"));
        workbook.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{id}\" r:id=\"rId{id}\"/>",
            escape_xml(&sheet.name)
        ));
        rels.push_str(&format!("<Relationship Id=\"rId{id}\" Type=\"{REL_NS}/worksheet\" Target=\"worksheets/sheet{id}.xml\"/>"));
        let mut ws = format!("<worksheet xmlns=\"{MAIN_NS}\"><sheetData>");
        let mut open_row = None;
        for (&(row, col), value) in &sheet.cells {
            control.check()?;
            if open_row != Some(row) {
                if open_row.is_some() {
                    append(&mut ws, "</row>")?;
                }
                append(&mut ws, &format!("<row r=\"{}\">", row + 1))?;
                open_row = Some(row);
            }
            let reference = format!("{}{}", col_name(col), row + 1);
            let body = match value {
                CellValue::String(s) => format!(
                    "t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is>",
                    escape_xml(s)
                ),
                CellValue::Number { raw, format, .. } => {
                    let style = format
                        .as_ref()
                        .map(|f| format!("s=\"{}\"", styles[f]))
                        .unwrap_or_default();
                    format!("{style}><v>{}</v>", escape_xml(raw))
                }
                CellValue::Boolean(b) => format!("t=\"b\"><v>{}</v>", u8::from(*b)),
                CellValue::Date(s) => format!("t=\"d\"><v>{}</v>", escape_xml(s)),
                CellValue::Error(s) => format!("t=\"e\"><v>{}</v>", escape_xml(s)),
            };
            append(&mut ws, &format!("<c r=\"{reference}\" {body}</c>"))?;
        }
        if open_row.is_some() {
            append(&mut ws, "</row>")?;
        }
        // A final explicit row retains empty trailing rows without dense expansion.
        if sheet.row_count > 0 && open_row != Some(sheet.row_count - 1) {
            append(&mut ws, &format!("<row r=\"{}\"/>", sheet.row_count))?;
        }
        append(&mut ws, "</sheetData></worksheet>")?;
        zip_file(&mut zip, &format!("xl/worksheets/sheet{id}.xml"), &ws)?;
    }
    types.push_str("</Types>");
    workbook.push_str("</sheets></workbook>");
    rels.push_str("</Relationships>");
    zip_file(&mut zip, "[Content_Types].xml", &types)?;
    zip_file(
        &mut zip,
        "_rels/.rels",
        &format!(
            "<Relationships xmlns=\"{PACKAGE_NS}\"><Relationship Id=\"rId1\" Type=\"{REL_NS}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"
        ),
    )?;
    zip_file(&mut zip, "xl/workbook.xml", &workbook)?;
    zip_file(&mut zip, "xl/_rels/workbook.xml.rels", &rels)?;
    control.check()?;
    Ok(zip
        .finish()
        .map_err(|e| failed(e.to_string()))?
        .into_inner())
}

pub fn export_to_ods(data: &SpreadsheetData) -> Result<Vec<u8>, JobError> {
    export_ods_with(data, Control(None))
}
fn export_ods_with(data: &SpreadsheetData, control: Control<'_>) -> Result<Vec<u8>, JobError> {
    validate_data(data, control)?;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip_file(
        &mut zip,
        "mimetype",
        "application/vnd.oasis.opendocument.spreadsheet",
    )?;
    zip_file(
        &mut zip,
        "META-INF/manifest.xml",
        "<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.spreadsheet\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/></manifest:manifest>",
    )?;
    let mut out = format!(
        "<office:document-content xmlns:office=\"{OFFICE_NS}\" xmlns:table=\"{TABLE_NS}\" xmlns:text=\"{TEXT_NS}\" office:version=\"1.2\"><office:body><office:spreadsheet>"
    );
    for sheet in &data.sheets {
        append(
            &mut out,
            &format!("<table:table table:name=\"{}\">", escape_xml(&sheet.name)),
        )?;
        let mut row = 0;
        let mut cells = sheet.cells.iter().peekable();
        while row < sheet.row_count {
            control.check()?;
            let next_row = cells.peek().map_or(sheet.row_count, |(p, _)| p.0);
            if row < next_row {
                append(
                    &mut out,
                    &format!(
                        "<table:table-row table:number-rows-repeated=\"{}\"><table:table-cell table:number-columns-repeated=\"{}\"/></table:table-row>",
                        next_row - row,
                        sheet.column_count.max(1)
                    ),
                )?;
                row = next_row;
                continue;
            }
            append(&mut out, "<table:table-row>")?;
            let mut column = 0;
            while cells.peek().is_some_and(|(p, _)| p.0 == row) {
                let (&(_, col), value) = cells.next().expect("peeked cell");
                if col > column {
                    append(
                        &mut out,
                        &format!(
                            "<table:table-cell table:number-columns-repeated=\"{}\"/>",
                            col - column
                        ),
                    )?;
                }
                let attributes = match value {
                    CellValue::String(_) | CellValue::Error(_) => {
                        "office:value-type=\"string\"".into()
                    }
                    CellValue::Number { raw, .. } => format!(
                        "office:value-type=\"float\" office:value=\"{}\"",
                        escape_xml(raw)
                    ),
                    CellValue::Boolean(b) => {
                        format!("office:value-type=\"boolean\" office:boolean-value=\"{b}\"")
                    }
                    CellValue::Date(s) => format!(
                        "office:value-type=\"date\" office:date-value=\"{}\"",
                        escape_xml(s)
                    ),
                };
                // string-value is authoritative and preserves ODF whitespace/newlines.
                let string_attr = if let CellValue::String(s) | CellValue::Error(s) = value {
                    format!(" office:string-value=\"{}\"", escape_xml_attribute(s))
                } else {
                    String::new()
                };
                append(
                    &mut out,
                    &format!(
                        "<table:table-cell {attributes}{string_attr}><text:p>{}</text:p></table:table-cell>",
                        ods_escape_text(value.text())
                    ),
                )?;
                column = col + 1;
            }
            if column < sheet.column_count {
                append(
                    &mut out,
                    &format!(
                        "<table:table-cell table:number-columns-repeated=\"{}\"/>",
                        sheet.column_count - column
                    ),
                )?;
            }
            append(&mut out, "</table:table-row>")?;
            row += 1;
        }
        append(&mut out, "</table:table>")?;
    }
    append(
        &mut out,
        "</office:spreadsheet></office:body></office:document-content>",
    )?;
    zip_file(&mut zip, "content.xml", &out)?;
    control.check()?;
    Ok(zip
        .finish()
        .map_err(|e| failed(e.to_string()))?
        .into_inner())
}
fn escape_xml_attribute(text: &str) -> String {
    escape_xml(text)
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
        .replace('\t', "&#9;")
}
fn ods_escape_text(text: &str) -> String {
    escape_xml(text)
        .replace(' ', "<text:s/>")
        .replace('\t', "<text:tab/>")
        .replace('\n', "<text:line-break/>")
        .replace('\r', "&#13;")
}

/// Each row/cell is labelled rather than squeezed into an unbounded-width table.
/// The document renderer embeds Unicode fonts, measures lines, wraps long cells
/// and paginates overflow, so no column or long value disappears off the page.
pub fn export_to_pdf(data: &SpreadsheetData) -> Result<Document, JobError> {
    export_pdf_with(data, Control(None))
}
fn export_pdf_with(data: &SpreadsheetData, control: Control<'_>) -> Result<Document, JobError> {
    validate_data(data, control)?;
    let mut pages = Vec::new();
    for sheet in &data.sheets {
        control.check()?;
        let mut text = format!("{}\n", sheet.name);
        for (&(row, col), value) in &sheet.cells {
            control.check()?;
            append(
                &mut text,
                &format!("{}{}: {}\n", col_name(col), row + 1, value.text()),
            )?;
        }
        pages.push(text);
    }
    let document = crate::document_backend::text_pages_to_pdf(&pages)?;
    control.check()?;
    Ok(document)
}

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
        !request.inputs.is_empty()
            && request.inputs.iter().all(|p| is_spreadsheet_path(p))
            && matches!((&request.operation, &request.options), (OperationId::Convert, OperationOptions::Convert(opts)) if matches!(opts.format, ConvertFormat::Xlsx | ConvertFormat::Ods | ConvertFormat::Csv | ConvertFormat::Tsv | ConvertFormat::Pdf))
    }
    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started = Instant::now();
        let mut outputs = Vec::new();
        let mut errors: Vec<_> = validate_request(&request)
            .into_iter()
            .map(|e| JobError::InvalidRequest {
                message: e.to_string(),
            })
            .collect();
        let control = Control(Some(&context));
        if errors.is_empty() {
            if let OperationOptions::Convert(opts) = &request.options {
                for input in &request.inputs {
                    let result = (|| {
                        control.check()?;
                        let data = extract_with(input, control)?;
                        let ext = match opts.format {
                            ConvertFormat::Xlsx => "xlsx",
                            ConvertFormat::Ods => "ods",
                            ConvertFormat::Csv => "csv",
                            ConvertFormat::Tsv => "tsv",
                            ConvertFormat::Pdf => "pdf",
                            _ => return Err(failed("unsupported spreadsheet target")),
                        };
                        if matches!(opts.format, ConvertFormat::Csv | ConvertFormat::Tsv) {
                            let delimiter = if opts.format == ConvertFormat::Csv {
                                ','
                            } else {
                                '\t'
                            };
                            let documents = export_delimited(&data, delimiter, control)?;
                            let records = data.sheets.iter().map(|s| s.row_count).collect();
                            return publish_sheets(
                                input,
                                &request.output,
                                ext,
                                delimiter,
                                documents,
                                records,
                                control,
                            );
                        }
                        let dest = resolve_dest_path(input, &request.output, None, ext)?;
                        let mut tx =
                            create_output_transaction(&dest, input, request.output.collision)?;
                        if opts.format == ConvertFormat::Pdf {
                            let mut pdf = export_pdf_with(&data, control)?;
                            control.check()?;
                            pdf.save(tx.staging_path())
                                .map_err(|e| failed(format!("saving workbook PDF: {e}")))?;
                        } else {
                            let bytes = match opts.format {
                                ConvertFormat::Xlsx => export_xlsx_with(&data, control)?,
                                ConvertFormat::Ods => export_ods_with(&data, control)?,
                                _ => return Err(failed("unsupported spreadsheet target")),
                            };
                            control.check()?;
                            fs::write(tx.staging_path(), bytes)
                                .map_err(|e| failed(e.to_string()))?;
                        }
                        control.check()?;
                        Ok(vec![tx.commit(&NonEmptyValidator).map_err(JobError::from)?])
                    })();
                    match result {
                        Ok(paths) => outputs.extend(paths),
                        Err(e) => {
                            errors.push(e);
                            if context.is_cancelled() {
                                break;
                            }
                        }
                    }
                }
            } else {
                errors.push(JobError::InvalidRequest {
                    message: "spreadsheet backend requires a conversion".into(),
                });
            }
        }
        let status = if context.is_cancelled() {
            JobStatus::Cancelled
        } else if errors.is_empty() {
            JobStatus::Completed
        } else {
            JobStatus::Failed
        };
        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: started.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}
/// Semantic check for a staged CSV/TSV: a regular UTF-8 file that reparses with
/// the same delimiter into exactly the source worksheet's record count. An empty
/// worksheet legitimately yields an empty file with zero records.
struct DelimitedValidator {
    delimiter: char,
    records: u32,
}
impl OutputValidator for DelimitedValidator {
    fn validate(&self, output: &Path) -> Result<(), crate::EngineError> {
        let invalid = |message: String| crate::EngineError::ValidationFailed {
            message: format!("{message}: {}", output.display()),
        };
        let meta = fs::symlink_metadata(output)?;
        if !meta.file_type().is_file() {
            return Err(invalid("output is not a regular file".into()));
        }
        let bytes = fs::read(output)?;
        let parsed = parse_delimited(&bytes, self.delimiter as u8, Control(None))
            .map_err(|e| invalid(format!("delimited output does not reparse ({e})")))?;
        let found = parsed.sheets[0].row_count;
        if found != self.records {
            return Err(invalid(format!(
                "delimited output has {found} records, expected {}",
                self.records
            )));
        }
        Ok(())
    }
}
/// Stage every worksheet before publishing any; a failed publication removes
/// the files this job already published so the conversion is all-or-nothing.
fn publish_sheets(
    input: &Path,
    output: &OutputSpec,
    ext: &str,
    delimiter: char,
    documents: Vec<(String, Vec<u8>)>,
    records: Vec<u32>,
    control: Control<'_>,
) -> Result<Vec<PathBuf>, JobError> {
    if records.len() != documents.len() {
        return Err(failed("worksheet record counts do not match documents"));
    }
    let fragments = if documents.len() == 1 {
        vec![None]
    } else {
        let names: Vec<String> = documents.iter().map(|(name, _)| name.clone()).collect();
        sheet_file_names(&names).into_iter().map(Some).collect()
    };
    let mut staged = Vec::with_capacity(documents.len());
    for ((_, bytes), fragment) in documents.into_iter().zip(&fragments) {
        control.check()?;
        let dest = resolve_dest_path(input, output, fragment.as_deref(), ext)?;
        let tx = create_output_transaction(&dest, input, output.collision)?;
        fs::write(tx.staging_path(), bytes).map_err(|e| failed(e.to_string()))?;
        staged.push(tx);
    }
    let mut published = Vec::with_capacity(staged.len());
    let result = (|| {
        for (tx, &records) in staged.iter_mut().zip(&records) {
            control.check()?;
            let validator = DelimitedValidator { delimiter, records };
            published.push(tx.commit(&validator).map_err(JobError::from)?);
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(published),
        Err(error) => {
            for path in &published {
                let _ = fs::remove_file(path);
            }
            Err(error)
        }
    }
}
fn resolve_dest_path(
    input: &Path,
    output: &OutputSpec,
    sheet: Option<&str>,
    ext: &str,
) -> Result<PathBuf, JobError> {
    let parent = match &output.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| failed("input has no parent"))?,
        OutputLocation::Directory(dir) => dir,
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("spreadsheet");
    let sheet = sheet.map_or(String::new(), |name| format!("-{name}"));
    Ok(parent.join(format!(
        "{}{}{}{}.{}",
        output.naming.prefix, stem, sheet, output.naming.suffix, ext
    )))
}
fn create_output_transaction(
    dest: &Path,
    source: &Path,
    policy: CollisionPolicy,
) -> Result<OutputTransaction, JobError> {
    let same = dest == source
        || matches!((dest.canonicalize(), source.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if same && policy == CollisionPolicy::AutoRename {
        OutputTransaction::new(dest, policy).map_err(JobError::from)
    } else {
        OutputTransaction::new_with_source(dest, source, policy).map_err(JobError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{ConvertOptions, JobId, OutputNaming};
    use tokio_util::sync::CancellationToken;

    fn archive(parts: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, contents) in parts {
            zip_file(&mut zip, name, contents).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }
    fn workbook_xml(worksheet: &str, extra: &[(&str, &str)]) -> Vec<u8> {
        let mut parts = vec![
            (
                "_rels/.rels",
                format!(
                    "<Relationships xmlns='{PACKAGE_NS}'><Relationship Id='w' Type='{REL_NS}/officeDocument' Target='xl/book.xml'/></Relationships>"
                ),
            ),
            (
                "xl/book.xml",
                format!(
                    "<x:workbook xmlns:x='{MAIN_NS}' xmlns:r='{REL_NS}'><x:sheets><x:sheet name='A &amp;lt;' r:id='second'/></x:sheets></x:workbook>"
                ),
            ),
            (
                "xl/_rels/book.xml.rels",
                format!(
                    "<Relationships xmlns='{PACKAGE_NS}'><Relationship Id='second' Type='{REL_NS}/worksheet' Target='worksheets/unusual.xml'/><Relationship Id='sst' Type='{REL_NS}/sharedStrings' Target='strings.xml'/><Relationship Id='styles' Type='{REL_NS}/styles' Target='styles.xml'/></Relationships>"
                ),
            ),
            ("xl/worksheets/unusual.xml", worksheet.into()),
            (
                "xl/strings.xml",
                format!("<sst xmlns='{MAIN_NS}'><si><t>&amp;lt;&#233;</t></si></sst>"),
            ),
            (
                "xl/styles.xml",
                format!(
                    "<styleSheet xmlns='{MAIN_NS}'><cellXfs><xf numFmtId='0'/><xf numFmtId='14'/></cellXfs></styleSheet>"
                ),
            ),
        ];
        for (name, value) in extra {
            if let Some(part) = parts.iter_mut().find(|p| p.0 == *name) {
                part.1 = (*value).into();
            } else {
                parts.push((name, (*value).into()));
            }
        }
        archive(
            &parts
                .iter()
                .map(|(n, v)| (*n, v.as_str()))
                .collect::<Vec<_>>(),
        )
    }
    fn sheet_xml(contents: &str) -> String {
        format!(
            "<x:worksheet xmlns:x='{MAIN_NS}'><x:sheetData>{contents}</x:sheetData></x:worksheet>"
        )
    }
    fn record(out: &mut Vec<u8>, kind: u16, payload: &[u8]) {
        out.extend(kind.to_le_bytes());
        out.extend((payload.len() as u16).to_le_bytes());
        out.extend(payload);
    }
    fn bof(kind: u16) -> Vec<u8> {
        let mut out = Vec::new();
        let mut payload = vec![0u8; 16];
        payload[..2].copy_from_slice(&0x0600u16.to_le_bytes());
        payload[2..4].copy_from_slice(&kind.to_le_bytes());
        record(&mut out, 0x0809, &payload);
        out
    }
    /// Genuine BIFF8 Workbook stream in a real CFB, including SST CONTINUE,
    /// compressed Latin-1, numeric runs, formula cached values and two sheets.
    fn genuine_xls() -> Vec<u8> {
        let mut globals = bof(5);
        record(&mut globals, 0x0042, &1200u16.to_le_bytes());
        let mut sst = Vec::new();
        sst.extend(2u32.to_le_bytes());
        sst.extend(2u32.to_le_bytes());
        sst.extend(4u16.to_le_bytes());
        sst.push(0);
        sst.extend(b"caf");
        record(&mut globals, 0x00FC, &sst);
        let mut continuation = vec![0, 0xE9];
        continuation.extend(4u16.to_le_bytes());
        continuation.push(1);
        for unit in "東京漢字".encode_utf16() {
            continuation.extend(unit.to_le_bytes());
        }
        record(&mut globals, 0x003C, &continuation);
        let mut bound_positions = Vec::new();
        for name in ["First", "Second"] {
            bound_positions.push(globals.len() + 4);
            let mut p = vec![0u8; 4];
            p.extend([0, 0, name.len() as u8, 0]);
            p.extend(name.bytes());
            record(&mut globals, 0x0085, &p);
        }
        record(&mut globals, 0x000A, &[]);
        let mut first = bof(0x10);
        let mut label = vec![0u8; 6];
        label.extend(0u32.to_le_bytes());
        record(&mut first, 0x00FD, &label);
        let mut mul = Vec::new();
        mul.extend(1u16.to_le_bytes());
        mul.extend(0u16.to_le_bytes());
        for n in [12u32, 34] {
            mul.extend(0u16.to_le_bytes());
            mul.extend(((n << 2) | 2).to_le_bytes());
        }
        mul.extend(1u16.to_le_bytes());
        record(&mut first, 0x00BD, &mul);
        let mut boolean = vec![0u8; 6];
        boolean[0] = 2;
        boolean.extend([1, 0]);
        record(&mut first, 0x0205, &boolean);
        let mut formula = vec![0u8; 22];
        formula[0] = 3;
        formula[6..14].copy_from_slice(&42f64.to_le_bytes());
        record(&mut first, 0x0006, &formula);
        record(&mut first, 0x000A, &[]);
        let second_offset = globals.len() + first.len();
        let mut second = bof(0x10);
        let mut label = vec![0u8; 6];
        label.extend(1u32.to_le_bytes());
        record(&mut second, 0x00FD, &label);
        record(&mut second, 0x000A, &[]);
        let first_offset = globals.len();
        globals[bound_positions[0]..bound_positions[0] + 4]
            .copy_from_slice(&(first_offset as u32).to_le_bytes());
        globals[bound_positions[1]..bound_positions[1] + 4]
            .copy_from_slice(&(second_offset as u32).to_le_bytes());
        globals.extend(first);
        globals.extend(second);
        let mut cfb = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        cfb.create_stream("/Workbook")
            .unwrap()
            .write_all(&globals)
            .unwrap();
        cfb.into_inner().into_inner()
    }

    #[test]
    fn xls_decodes_real_container_sheets_sst_types_and_cached_formula() {
        let data = parse_xls(&genuine_xls()).unwrap();
        assert_eq!(
            data.sheets
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["First", "Second"]
        );
        assert_eq!(data.sheets[0].cells[&(0, 0)].text(), "café");
        assert_eq!(data.sheets[0].cells[&(1, 0)].text(), "12");
        assert_eq!(data.sheets[0].cells[&(1, 1)].text(), "34");
        assert_eq!(data.sheets[0].cells[&(2, 0)], CellValue::Boolean(true));
        assert_eq!(data.sheets[0].cells[&(3, 0)].text(), "42");
        assert_eq!(data.sheets[1].cells[&(0, 0)].text(), "東京漢字");
        for output in [
            export_to_xlsx(&data).unwrap(),
            export_to_ods(&data).unwrap(),
        ] {
            assert!(output.starts_with(b"PK"));
        }
    }
    #[test]
    fn xls_rejects_plaintext_and_unbounded_dimensions() {
        assert!(parse_xls(b"Quarter\tSales\nQ1\t1000\n").is_err());
        let mut stream = bof(5);
        let mut bound = vec![0u8; 4];
        bound.extend([0, 0, 1, 0, b'S']);
        let position = stream.len() + 4;
        record(&mut stream, 0x0085, &bound);
        record(&mut stream, 0x000A, &[]);
        let offset = stream.len();
        stream[position..position + 4].copy_from_slice(&(offset as u32).to_le_bytes());
        stream.extend(bof(0x10));
        let mut number = vec![0u8; 14];
        number[..2].copy_from_slice(&65535u16.to_le_bytes());
        number[2..4].copy_from_slice(&65535u16.to_le_bytes());
        record(&mut stream, 0x0203, &number);
        record(&mut stream, 0x000A, &[]);
        assert!(preflight_biff(&stream, Control(None)).is_err());
    }
    #[test]
    fn xlsx_relationship_coordinates_namespaces_entities_and_dates() {
        let ws = sheet_xml(
            "<x:row r='1'/><x:row r='100'><x:c r='B100' t='s'><x:v>0</x:v></x:c><x:c r='C100' s='1'><x:v>45292</x:v></x:c></x:row>",
        );
        let data = parse_xlsx(&workbook_xml(&ws, &[])).unwrap();
        assert_eq!(data.sheets[0].name, "A &lt;");
        assert_eq!(data.sheets[0].row_count, 100);
        assert_eq!(data.sheets[0].cells.len(), 2);
        assert_eq!(data.sheets[0].cells[&(99, 1)].text(), "&lt;é");
        assert_eq!(data.sheets[0].cells[&(99, 2)].text(), "2024-01-01");
        let csv = String::from_utf8(export_to_csv(&data).unwrap()).unwrap();
        assert_eq!(csv.lines().count(), 100);
        assert!(csv.ends_with(",&lt;é,2024-01-01\r\n"));
    }
    #[test]
    fn xlsx_format_codes_share_the_text_budget() {
        let code = "#,##0.0";
        let styles = format!(
            "<styleSheet xmlns='{MAIN_NS}'><numFmts count='1'><numFmt numFmtId='164' formatCode='{code}'/></numFmts><cellXfs count='2'><xf numFmtId='164'/><xf numFmtId='164'/></cellXfs></styleSheet>"
        );
        let sheet =
            sheet_xml("<x:row><x:c s='0'><x:v>1</x:v></x:c><x:c s='1'><x:v>2</x:v></x:c></x:row>");
        let bytes = workbook_xml(&sheet, &[("xl/styles.xml", &styles)]);
        // One definition, two styles, and two numeric cells each retain a code.
        let other_text = ["A &lt;", "&lt;é", "1", "2", "1.0", "2.0"];
        let text_bytes = 5 * code.len() + other_text.iter().map(|s| s.len()).sum::<usize>();
        let mut budget = Budget::new(Control(None));
        budget.remaining_text = text_bytes;
        let data = parse_xlsx_budgeted(&bytes, budget).unwrap();
        assert_eq!(data.sheets[0].cells[&(0, 0)].text(), "1.0");
        assert_eq!(data.sheets[0].cells[&(0, 1)].text(), "2.0");

        let mut budget = Budget::new(Control(None));
        budget.remaining_text = text_bytes - 1;
        assert_eq!(
            parse_xlsx_budgeted(&bytes, budget).unwrap_err(),
            failed("workbook exceeds text budget")
        );
    }
    #[test]
    fn xlsx_rejects_missing_parts_bad_indexes_coordinates_and_xml() {
        for contents in [
            "<x:row><x:c r='XFE1'><x:v>1</x:v></x:c></x:row>",
            "<x:row><x:c t='s'><x:v>4</x:v></x:c></x:row>",
            "<x:row r='1'><x:c r='A100'/></x:row>",
            "<x:row>",
        ] {
            assert!(parse_xlsx(&workbook_xml(&sheet_xml(contents), &[])).is_err());
        }
        let ws = sheet_xml("");
        assert!(parse_xlsx(&workbook_xml(&ws, &[("xl/_rels/book.xml.rels", &format!("<Relationships xmlns='{PACKAGE_NS}'><Relationship Id='second' Type='{REL_NS}/worksheet' Target='missing.xml'/></Relationships>"))])).is_err());
        assert!(parse_xlsx(&workbook_xml(&ws, &[("xl/strings.xml", "<broken>")])).is_err());
    }
    #[test]
    fn strings_whitespace_empty_records_and_large_identifiers_roundtrip() {
        let source = b"\"  account  \",1e3,123456789012345678901234567890,=SUM(A2),+123,-5,@user,\"\ttext\"\r\n,,\r\n\"\"\r\n";
        let data = parse_csv(source).unwrap();
        assert_eq!(data.sheets[0].row_count, 3);
        assert_eq!(data.sheets[0].cells[&(0, 0)].text(), "  account  ");
        for reparsed in [
            parse_xlsx(&export_to_xlsx(&data).unwrap()).unwrap(),
            parse_ods(&export_to_ods(&data).unwrap()).unwrap(),
            parse_csv(&export_to_csv(&data).unwrap()).unwrap(),
            parse_tsv(&export_to_tsv(&data).unwrap()).unwrap(),
        ] {
            assert_eq!(reparsed.sheets[0].cells, data.sheets[0].cells);
            assert_eq!(reparsed.sheets[0].row_count, 3);
        }
    }
    #[test]
    fn ods_preserves_large_repetitions_sparse_gaps_types_and_entities() {
        let content = format!(
            "<o:document-content xmlns:o='{OFFICE_NS}' xmlns:t='{TABLE_NS}' xmlns:x='{TEXT_NS}'><o:body><o:spreadsheet><t:table t:name='Data'><t:table-row t:number-rows-repeated='101'><t:table-cell t:number-columns-repeated='51'/><t:table-cell o:value-type='string'><x:p>&amp;lt;&#233;<x:s x:c='2'/>X</x:p></t:table-cell><t:table-cell o:value-type='date' o:date-value='2024-02-29'/></t:table-row></t:table></o:spreadsheet></o:body></o:document-content>"
        );
        let data = parse_ods(&archive(&[("content.xml", &content)])).unwrap();
        let sheet = &data.sheets[0];
        assert_eq!((sheet.row_count, sheet.column_count), (101, 53));
        assert_eq!(sheet.cells.len(), 202);
        assert_eq!(sheet.cells[&(100, 51)].text(), "&lt;é  X");
        assert_eq!(
            sheet.cells[&(100, 52)],
            CellValue::Date("2024-02-29".into())
        );
        assert_eq!(parse_ods(&export_to_ods(&data).unwrap()).unwrap(), data);
    }
    #[test]
    fn ods_mimetype_is_first_and_stored() {
        let data = parse_csv(b"a,1\r\n").unwrap();
        let bytes = export_to_ods(&data).unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let first = archive.by_index(0).unwrap();
        assert_eq!(first.name().unwrap(), "mimetype");
        assert_eq!(first.compression(), zip::CompressionMethod::Stored);
    }
    #[test]
    fn quotas_fail_without_clamping_or_dense_allocation() {
        let content = format!(
            "<o:document-content xmlns:o='{OFFICE_NS}' xmlns:t='{TABLE_NS}'><o:body><o:spreadsheet><t:table t:name='S'><t:table-row t:number-rows-repeated='1048576'><t:table-cell t:number-columns-repeated='16384'/></t:table-row></t:table></o:spreadsheet></o:body></o:document-content>"
        );
        let data = parse_ods(&archive(&[("content.xml", &content)])).unwrap();
        assert!(data.sheets[0].cells.is_empty());
        assert_eq!(data.sheets[0].row_count, MAX_ROWS);
        let oversized = content.replace("<t:table-cell t:number-columns-repeated='16384'/>", "<t:table-cell t:number-columns-repeated='16384' o:value-type='string' o:string-value='X'/>");
        assert!(parse_ods(&archive(&[("content.xml", &oversized)])).is_err());
        assert!(parse_xlsx(&vec![0u8; MAX_INPUT + 1]).is_err());
        let mut budget = Budget::new(Control(None));
        budget.text(MAX_TEXT).unwrap();
        assert!(budget.text(1).is_err());
    }
    #[test]
    fn unicode_long_cell_pdf_wraps_and_paginates_without_replacement() {
        let value = "Éléonore 東京 € ".repeat(3000);
        let data = parse_csv(format!("\"{value}\"\n").as_bytes()).unwrap();
        let mut pdf = export_to_pdf(&data).unwrap();
        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes).unwrap();
        let loaded = Document::load_mem(&bytes).unwrap();
        assert!(loaded.get_pages().len() > 1);
        let text = loaded
            .extract_text(&loaded.get_pages().keys().copied().collect::<Vec<_>>())
            .unwrap();
        assert!(text.contains("Éléonore"));
        assert!(text.contains("東京"));
        assert!(!text.contains('?'));
    }
    #[test]
    fn cancellation_inside_processing_stops_before_publication() {
        let token = CancellationToken::new();
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        let context = JobContext::new(token.clone(), sender);
        token.cancel();
        assert!(matches!(
            parse_delimited(b"A,B\n1,2\n", b',', Control(Some(&context))),
            Err(JobError::Cancelled)
        ));
        assert!(matches!(
            parse_xls_with(&genuine_xls(), Control(Some(&context))),
            Err(JobError::Cancelled)
        ));
    }
    #[tokio::test]
    async fn genuine_xls_input_converts_to_every_supported_target_locally() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("legacy.xls");
        let original = genuine_xls();
        fs::write(&input, &original).unwrap();
        for format in [
            ConvertFormat::Xlsx,
            ConvertFormat::Ods,
            ConvertFormat::Csv,
            ConvertFormat::Tsv,
            ConvertFormat::Pdf,
        ] {
            let (sender, _receiver) = tokio::sync::mpsc::channel(1);
            let context = JobContext::new(CancellationToken::new(), sender);
            let result = SpreadsheetBackend
                .execute(
                    JobRequest {
                        id: JobId::new(),
                        operation: OperationId::Convert,
                        inputs: vec![input.clone()],
                        output: OutputSpec {
                            location: OutputLocation::SameDirectory,
                            collision: CollisionPolicy::Fail,
                            naming: OutputNaming::default(),
                        },
                        options: OperationOptions::Convert(ConvertOptions {
                            format,
                            quality: None,
                        }),
                    },
                    context,
                )
                .await;
            assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
            if matches!(format, ConvertFormat::Csv | ConvertFormat::Tsv) {
                let ext = if format == ConvertFormat::Csv {
                    "csv"
                } else {
                    "tsv"
                };
                let first = dir.path().join(format!("legacy-First.{ext}"));
                let second = dir.path().join(format!("legacy-Second.{ext}"));
                assert_eq!(result.outputs, vec![first.clone(), second.clone()]);
                let first = fs::read_to_string(first).unwrap();
                assert!(first.contains("café"), "{first}");
                assert!(first.contains("12") && first.contains("34"), "{first}");
                assert!(first.contains("42"), "{first}");
                let second = fs::read_to_string(second).unwrap();
                assert!(second.contains("東京漢字"), "{second}");
                assert!(!second.contains("café"), "{second}");
            } else {
                assert_eq!(result.outputs.len(), 1);
            }
        }
        assert_eq!(fs::read(&input).unwrap(), original);
    }
    #[tokio::test]
    async fn empty_worksheet_publishes_zero_record_delimited_file() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("book.ods");
        let mut data = parse_csv(b"A,B\r\n1,2\r\n").unwrap();
        data.sheets[0].name = "Filled".into();
        data.sheets.push(WorksheetData::new("Blank".into()));
        fs::write(&input, export_to_ods(&data).unwrap()).unwrap();
        for (format, ext) in [(ConvertFormat::Csv, "csv"), (ConvertFormat::Tsv, "tsv")] {
            let (sender, _receiver) = tokio::sync::mpsc::channel(1);
            let context = JobContext::new(CancellationToken::new(), sender);
            let result = SpreadsheetBackend
                .execute(
                    JobRequest {
                        id: JobId::new(),
                        operation: OperationId::Convert,
                        inputs: vec![input.clone()],
                        output: OutputSpec {
                            location: OutputLocation::SameDirectory,
                            collision: CollisionPolicy::Fail,
                            naming: OutputNaming::default(),
                        },
                        options: OperationOptions::Convert(ConvertOptions {
                            format,
                            quality: None,
                        }),
                    },
                    context,
                )
                .await;
            assert_eq!(result.status, JobStatus::Completed, "{:?}", result.errors);
            let filled = dir.path().join(format!("book-Filled.{ext}"));
            let blank = dir.path().join(format!("book-Blank.{ext}"));
            assert_eq!(result.outputs, vec![filled.clone(), blank.clone()]);
            let delimiter = if ext == "csv" { ',' } else { '\t' };
            assert_eq!(
                fs::read_to_string(filled).unwrap(),
                format!("A{delimiter}B\r\n1{delimiter}2\r\n")
            );
            assert_eq!(fs::read(blank).unwrap(), b"");
        }
        // The semantic validator still rejects record-count drift and bad bytes.
        let staged = dir.path().join("staged.csv");
        fs::write(&staged, b"").unwrap();
        let validator = DelimitedValidator {
            delimiter: ',',
            records: 0,
        };
        assert!(validator.validate(&staged).is_ok());
        let expect_one = DelimitedValidator {
            delimiter: ',',
            records: 1,
        };
        assert!(expect_one.validate(&staged).is_err());
        fs::write(&staged, b"\xff\r\n").unwrap();
        assert!(expect_one.validate(&staged).is_err());
        fs::write(&staged, b"\"open\r\n").unwrap();
        assert!(expect_one.validate(&staged).is_err());
    }
    #[test]
    fn sheet_file_names_are_path_safe_and_unique() {
        let names = ["a/b", "..", "A/B", "\0x", "  ", &"z".repeat(300)].map(String::from);
        let out = sheet_file_names(&names);
        assert_eq!(out[0], "a_b");
        assert_eq!(out[1], "_");
        assert_eq!(out[2], "A_B-2");
        assert_eq!(out[3], "_x");
        assert_eq!(out[4], "Sheet5");
        assert_eq!(out[5].chars().count(), MAX_SHEET_FILE_NAME);
        assert!(
            out.iter()
                .all(|n| !n.contains(['/', '\\', '\0']) && !n.contains(".."))
        );
    }
}
