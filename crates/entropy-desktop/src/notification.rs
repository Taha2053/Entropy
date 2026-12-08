// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frontend-independent wording of job-result notifications.

use entropy_core::jobs::{JobError, JobResult, JobStatus};
use std::fmt::Write as _;

/// A notification ready to be handed to a native delivery backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationMessage {
    pub title: &'static str,
    pub body: String,
}

/// Wording for a finished job. `None` for jobs that are still pending or running.
pub fn notification_for_result(result: &JobResult) -> Option<NotificationMessage> {
    let (title, body) = match result.status {
        JobStatus::Completed => {
            let mut body = match result.outputs.as_slice() {
                [path] => format!("Output ready: {}", path.display()),
                outputs => format!("{} validated outputs are ready", outputs.len()),
            };
            for notice in &result.errors {
                if matches!(
                    notice,
                    JobError::ArchiveLinksSkipped { .. } | JobError::SignedPdf
                ) {
                    write!(body, ". {notice}").expect("writing to String cannot fail");
                }
            }
            ("Entropy finished processing", body)
        }
        JobStatus::Failed
            if !result.errors.is_empty()
                && result
                    .errors
                    .iter()
                    .all(|e| matches!(e, JobError::AlreadyCompact { .. })) =>
        {
            (
                "Already well compressed",
                "No smaller version was possible without losing quality; the original was kept"
                    .to_string(),
            )
        }
        JobStatus::Failed => (
            "Entropy could not process the selection",
            result
                .errors
                .first()
                .map(ToString::to_string)
                .unwrap_or_else(|| "The operation failed".to_string()),
        ),
        JobStatus::Cancelled => (
            "Entropy operation cancelled",
            "No output was published".to_string(),
        ),
        JobStatus::Pending | JobStatus::Running => return None,
    };
    Some(NotificationMessage { title, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::JobId;
    use std::path::PathBuf;

    fn result(status: JobStatus, outputs: Vec<PathBuf>, errors: Vec<JobError>) -> JobResult {
        JobResult {
            id: JobId::new(),
            status,
            outputs,
            errors,
            duration_ms: 0,
            size_delta: None,
        }
    }

    #[test]
    fn running_jobs_are_silent() {
        assert_eq!(
            notification_for_result(&result(JobStatus::Running, vec![], vec![])),
            None
        );
        assert_eq!(
            notification_for_result(&result(JobStatus::Pending, vec![], vec![])),
            None
        );
    }

    #[test]
    fn completed_archive_notifications_report_skipped_links() {
        for (count, notice) in [(1, "1 link skipped"), (3, "3 links skipped")] {
            let message = notification_for_result(&result(
                JobStatus::Completed,
                vec![PathBuf::from("output.zip")],
                vec![JobError::ArchiveLinksSkipped { count }],
            ))
            .unwrap();
            assert_eq!(message.title, "Entropy finished processing");
            assert_eq!(message.body, format!("Output ready: output.zip. {notice}"));
        }
    }

    #[test]
    fn signed_pdf_refusals_are_explained_even_for_mixed_results() {
        for (status, outputs) in [
            (JobStatus::Failed, vec![]),
            (
                JobStatus::Completed,
                vec![PathBuf::from("other_compressed.pdf")],
            ),
        ] {
            let message =
                notification_for_result(&result(status, outputs, vec![JobError::SignedPdf]))
                    .unwrap();
            assert!(message.body.contains("This PDF is digitally signed; compressing it would invalidate the signature. The original was left unchanged."));
        }
    }
}
