// SPDX-License-Identifier: AGPL-3.0-or-later
//! Office conversion through the verified private LibreOffice bundle.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use entropy_core::jobs::JobError;
use tokio_util::sync::CancellationToken;

use crate::bundle::EngineKind;
use crate::process::{ProcessRunner, ProcessSpec};

const MAX_INPUT_BYTES: u64 = 100 * 1024 * 1024;
const MAX_OUTPUT_BYTES: u64 = 512 * 1024 * 1024;
const PRIVATE_PROFILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry">
<item oor:path="/org.openoffice.Office.Common/Security/Scripting">
<prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop>
<prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop>
<prop oor:name="BlockUntrustedRefererLinks" oor:op="fuse"><value>true</value></prop>
</item>
<item oor:path="/org.openoffice.Office.Writer/Content/Update">
<prop oor:name="Link" oor:op="fuse"><value>2</value></prop>
</item>
<item oor:path="/org.openoffice.Office.Calc/Content/Update">
<prop oor:name="Link" oor:op="fuse"><value>2</value></prop>
</item>
</oor:items>"#;

/// PDF import destination. Both modes retain graphical page content through
/// LibreOffice's native PDF importers rather than extracting text or rasterizing.
#[derive(Debug, Clone, Copy)]
pub enum PdfOfficeFormat {
    Pptx,
    Docx,
}

impl PdfOfficeFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Pptx => "pptx",
            Self::Docx => "docx",
        }
    }

    fn import_filter(self) -> &'static str {
        match self {
            Self::Pptx => "impress_pdf_import",
            Self::Docx => "writer_pdf_import",
        }
    }

    fn export_filter(self) -> &'static str {
        match self {
            Self::Pptx => "pptx:Impress MS PowerPoint 2007 XML",
            Self::Docx => "docx:Office Open XML Text",
        }
    }

    fn pdf_filter(self) -> &'static str {
        match self {
            Self::Pptx => PRESENTATION_PDF_FILTER,
            Self::Docx => "pdf:writer_pdf_Export",
        }
    }
}

const PRESENTATION_PDF_FILTER: &str =
    "pdf:impress_pdf_Export:{\"ExportHiddenSlides\":{\"type\":\"boolean\",\"value\":\"true\"}}";

#[derive(Debug, Clone)]
pub struct OfficeRenderer {
    runner: Arc<ProcessRunner>,
}

impl OfficeRenderer {
    pub fn new(runner: Arc<ProcessRunner>) -> Self {
        Self { runner }
    }

    /// Write a validated PDF to an exclusively created staging path.
    /// The caller owns final publication through its output transaction.
    pub async fn render_to_pdf(
        &self,
        input: &Path,
        destination: &Path,
        cancellation: CancellationToken,
    ) -> Result<(), JobError> {
        self.convert(input, destination, None, cancellation).await
    }

    /// Import every PDF page, then reopen the office output using the same
    /// private engine and validate the resulting PDF page count before staging.
    pub async fn export_pdf(
        &self,
        input: &Path,
        destination: &Path,
        format: PdfOfficeFormat,
        cancellation: CancellationToken,
    ) -> Result<(), JobError> {
        self.convert(input, destination, Some(format), cancellation)
            .await
    }

    async fn convert(
        &self,
        input: &Path,
        destination: &Path,
        format: Option<PdfOfficeFormat>,
        cancellation: CancellationToken,
    ) -> Result<(), JobError> {
        self.runner.bundle().path(EngineKind::LibreOffice)?;
        check_cancelled(&cancellation)?;
        let parent = destination
            .parent()
            .ok_or_else(|| JobError::InvalidRequest {
                message: "office staging destination has no parent".into(),
            })?;
        let mut temporary = tempfile::Builder::new();
        temporary.prefix(".entropy-office-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = temporary.tempdir_in(parent).map_err(office_io)?;
        let extension = if format.is_some() {
            "pdf"
        } else {
            input
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| {
                    extension.len() <= 8
                        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
                .unwrap_or("bin")
        };
        let staged_input = directory.path().join(format!("input.{extension}"));
        copy_regular_bounded(
            input,
            &staged_input,
            if format.is_some() {
                crate::pdf::MAX_PDF_INPUT_BYTES
            } else {
                MAX_INPUT_BYTES
            },
            &cancellation,
        )?;
        let expected_pages = if format.is_some() {
            Some(pdf_page_count(&staged_input)?)
        } else {
            None
        };

        let profile = directory.path().join("profile");
        fs::create_dir(&profile).map_err(office_io)?;
        fs::create_dir(profile.join("user")).map_err(office_io)?;
        fs::write(
            profile.join("user/registrymodifications.xcu"),
            PRIVATE_PROFILE,
        )
        .map_err(office_io)?;
        let output = directory.path().join("output");
        fs::create_dir(&output).map_err(office_io)?;
        self.run_conversion(
            &staged_input,
            &output,
            &profile,
            format.map(PdfOfficeFormat::import_filter),
            format.map_or(PRESENTATION_PDF_FILTER, PdfOfficeFormat::export_filter),
            cancellation.clone(),
        )
        .await?;
        let produced = output.join(format!(
            "input.{}",
            format.map_or("pdf", PdfOfficeFormat::extension)
        ));
        // LibreOffice can exit successfully without producing a conversion.
        // Check the file before handing it back to the native importer.
        require_regular_bounded(&produced, MAX_OUTPUT_BYTES)?;
        if let Some(format) = format {
            let validation = directory.path().join("validation");
            fs::create_dir(&validation).map_err(office_io)?;
            self.run_conversion(
                &produced,
                &validation,
                &profile,
                None,
                format.pdf_filter(),
                cancellation.clone(),
            )
            .await?;
            let actual_pages = pdf_page_count(&validation.join("input.pdf"))?;
            if expected_pages != Some(actual_pages) {
                return Err(JobError::ValidationFailed {
                    message: format!(
                        "office round trip changed page count: expected {}, found {actual_pages}",
                        expected_pages.unwrap_or_default()
                    ),
                });
            }
        } else {
            pdf_page_count(&produced)?;
        }
        check_cancelled(&cancellation)?;
        copy_regular_bounded(&produced, destination, MAX_OUTPUT_BYTES, &cancellation)
    }

    async fn run_conversion(
        &self,
        input: &Path,
        output: &Path,
        profile: &Path,
        import_filter: Option<&str>,
        export_filter: &str,
        cancellation: CancellationToken,
    ) -> Result<(), JobError> {
        check_cancelled(&cancellation)?;
        let profile = std::path::absolute(profile).map_err(office_io)?;
        let mut profile_url = String::from("file://");
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for &byte in profile.as_os_str().as_encoded_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
                profile_url.push(char::from(byte));
            } else {
                profile_url.push('%');
                profile_url.push(char::from(HEX[usize::from(byte >> 4)]));
                profile_url.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
        let mut args = vec![
            OsString::from(format!("-env:UserInstallation={profile_url}")),
            // The default shared extension cache lives inside the private engine
            // tree; keep runtime writes out of the verified bundle.
            OsString::from(format!(
                "-env:UNO_SHARED_PACKAGES_CACHE={profile_url}/shared-uno-packages"
            )),
            OsString::from("--headless"),
            OsString::from("--nodefault"),
            OsString::from("--nolockcheck"),
            OsString::from("--nocrashreport"),
            OsString::from("--norestore"),
            OsString::from("--nologo"),
        ];
        if let Some(filter) = import_filter {
            args.push(OsString::from(format!("--infilter={filter}")));
        }
        args.extend([
            OsString::from("--convert-to"),
            OsString::from(export_filter),
            OsString::from("--outdir"),
            output.as_os_str().to_owned(),
            input.as_os_str().to_owned(),
        ]);
        // soffice.bin exits with 81 (E_RESTART) after initializing a fresh user
        // profile; oosplash normally relaunches it once, so do the same.
        const OFFICE_RESTART_EXIT: i32 = 81;
        let mut restarted = false;
        let result = loop {
            let spec = ProcessSpec::new(EngineKind::LibreOffice, args.iter().cloned())
                .wall_timeout(Duration::from_secs(60))
                .output_file_limit(MAX_OUTPUT_BYTES);
            match self.runner.run(spec, cancellation.clone(), None).await {
                Err(crate::EngineError::ProcessFailed { status, .. })
                    if !restarted && status.code() == Some(OFFICE_RESTART_EXIT) =>
                {
                    restarted = true;
                    check_cancelled(&cancellation)?;
                }
                result => break result?,
            }
        };
        if !result.success() {
            return Err(JobError::EngineFailed {
                message: format!("office conversion failed: {}", result.stderr_string_lossy()),
            });
        }
        Ok(())
    }
}

fn office_io(error: io::Error) -> JobError {
    JobError::EngineFailed {
        message: format!("office processing I/O: {error}"),
    }
}

fn check_cancelled(cancellation: &CancellationToken) -> Result<(), JobError> {
    if cancellation.is_cancelled() {
        Err(JobError::Cancelled)
    } else {
        Ok(())
    }
}

fn open_regular_bounded(path: &Path, limit: u64) -> Result<File, JobError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let source = options.open(path).map_err(office_io)?;
    let metadata = source.metadata().map_err(office_io)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(JobError::InvalidRequest {
            message: format!(
                "office file must be nonempty, regular, and no larger than {limit} bytes"
            ),
        });
    }
    Ok(source)
}

fn require_regular_bounded(path: &Path, limit: u64) -> Result<(), JobError> {
    open_regular_bounded(path, limit).map(|_| ())
}

fn pdf_page_count(path: &Path) -> Result<usize, JobError> {
    require_regular_bounded(path, MAX_OUTPUT_BYTES)?;
    let pages = crate::pdf::parse_pdf_bounded(path, None)?.get_pages().len();
    if pages == 0 {
        return Err(JobError::ValidationFailed {
            message: "office renderer produced no PDF pages".into(),
        });
    }
    Ok(pages)
}

fn copy_regular_bounded(
    input: &Path,
    destination: &Path,
    limit: u64,
    cancellation: &CancellationToken,
) -> Result<(), JobError> {
    check_cancelled(cancellation)?;
    let mut source = open_regular_bounded(input, limit)?;
    let expected = source.metadata().map_err(office_io)?.len();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut target = options.open(destination).map_err(office_io)?;
    let result = (|| {
        let mut copied = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            check_cancelled(cancellation)?;
            let count = source.read(&mut buffer).map_err(office_io)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .ok_or_else(|| JobError::InvalidRequest {
                    message: "office file size overflow".into(),
                })?;
            if copied > limit {
                return Err(JobError::InvalidRequest {
                    message: "office file exceeded its limit while staging".into(),
                });
            }
            target.write_all(&buffer[..count]).map_err(office_io)?;
        }
        if copied != expected {
            return Err(JobError::InvalidRequest {
                message: "office file changed while staging".into(),
            });
        }
        target.flush().map_err(office_io)?;
        target.sync_all().map_err(office_io)?;
        check_cancelled(cancellation)
    })();
    if result.is_err() {
        drop(target);
        let _ = fs::remove_file(destination);
    }
    result
}
