// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wheel action execution.
//!
//! Option and output construction are fixed here: the same
//! [`OperationOptions`] per action, the same output spec, and the same
//! collision policy (drag executions rename, never overwrite).

use std::path::{Path, PathBuf};

use entropy_core::capabilities::{FileManagementAction, OperationId, WheelAction};
use entropy_core::config::{CollisionPolicy, CompressionPreset, Settings};
use entropy_core::detection::{DetectedFile, FileKind, detect_paths};
use entropy_core::jobs::{
    ArchiveFormat, CompressOptions, CompressionMode, ConvertFormat, ConvertOptions,
    CreateArchiveOptions, ExtractArchiveOptions, JobId, JobRequest, MediaCompressOptions,
    MediaConvertOptions, MediaPreset, OperationOptions, OutputLocation, OutputNaming, OutputSpec,
};
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;

/// Experimental presentation must not advertise an unimplemented surface.
pub(crate) fn is_available(action: WheelAction) -> bool {
    match action {
        WheelAction::FileAction(
            action @ (FileManagementAction::Share | FileManagementAction::SendBluetooth),
        ) => crate::native_share::available(action),
        WheelAction::FileAction(FileManagementAction::Float) => true,
        WheelAction::FileAction(FileManagementAction::Terminal) => {
            entropy_desktop::terminal::available()
        }
        _ => true,
    }
}

/// Execute a wheel action for the given selection.
pub fn execute(app: &AppHandle, action: WheelAction, paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    crate::shortcuts::remember_operation(app, action, paths);
    let file_operation = match action {
        WheelAction::FileAction(FileManagementAction::Float) => {
            Some(crate::floating_shelf::show(app, paths))
        }
        WheelAction::FileAction(
            action @ (FileManagementAction::Share | FileManagementAction::SendBluetooth),
        ) => Some(crate::native_share::start(app, action, paths)),
        WheelAction::FileAction(FileManagementAction::Move) => {
            Some(crate::native_file_actions::start_move(app, paths))
        }
        WheelAction::FileAction(FileManagementAction::Duplicate) => {
            Some(crate::native_file_actions::duplicate(app, paths))
        }
        _ => None,
    };
    if let Some(result) = file_operation {
        if let Err(error) = result {
            status_error(app, &error);
        }
        return;
    }
    let clipboard = match action {
        WheelAction::FileAction(FileManagementAction::Copy) => Some((
            crate::native_clipboard::copy_files(app, paths),
            "Files copied",
        )),
        WheelAction::FileAction(FileManagementAction::CopyPath) => Some((
            crate::native_clipboard::copy_paths(app, paths),
            "Paths copied",
        )),
        WheelAction::FileAction(FileManagementAction::Terminal) => {
            Some((entropy_desktop::terminal::open(paths), "Terminal opened"))
        }
        _ => None,
    };
    if let Some((result, message)) = clipboard {
        match result {
            Ok(()) => status_info(app, message),
            Err(error) => status_error(app, &error),
        }
        return;
    }
    let settings = app.state::<AppState>().settings();
    let (detected, errors) = detect_paths(paths);
    if !errors.is_empty() || detected.len() != paths.len() {
        status_error(
            app,
            "The complete file selection is no longer readable; select the files again",
        );
        return;
    }

    // A single raster image opens the visual editor for crop/resize/rotate.
    if let WheelAction::Tool(op @ (OperationId::Resize | OperationId::Crop | OperationId::Rotate)) =
        action
        && crate::image_editor::supports(paths, &detected, op)
    {
        if let Err(error) = crate::image_editor::open(app, paths, &detected, op) {
            status_error(app, &error);
        }
        return;
    }

    if let WheelAction::Tool(OperationId::OrganizePdf) = action {
        if let Err(error) = crate::pdf_organizer::open(app, paths, &detected) {
            status_error(app, &error);
        }
        return;
    }

    let request = match build_request(action, paths, &detected, &settings) {
        Ok(request) => request,
        Err(RequestError::MetadataEditor) => {
            if let Err(error) = crate::metadata_editor::open(app, paths, &detected) {
                status_error(app, &error);
            }
            return;
        }
        Err(RequestError::OperationDialog(operation)) => {
            if let Err(error) = crate::operation_dialogs::open(app, operation, &detected, &settings)
            {
                status_error(app, &error);
            }
            return;
        }
        Err(RequestError::Unsupported(name)) => {
            status_error(app, &format!("{name} is not available in this build yet"));
            return;
        }
    };
    submit(app, request);
}

enum RequestError {
    Unsupported(&'static str),
    MetadataEditor,
    OperationDialog(OperationId),
}

fn is_media(detected: &[DetectedFile]) -> bool {
    !detected.is_empty()
        && detected
            .iter()
            .all(|file| matches!(file.kind, FileKind::Video | FileKind::Audio))
}

fn build_request(
    action: WheelAction,
    paths: &[PathBuf],
    detected: &[DetectedFile],
    settings: &Settings,
) -> Result<JobRequest, RequestError> {
    let inputs = paths.to_vec();
    match action {
        WheelAction::Convert(format) => {
            let options = if is_media(detected) {
                OperationOptions::MediaConvert(MediaConvertOptions {
                    format,
                    preset: MediaPreset::Balanced,
                    custom: None,
                })
            } else {
                OperationOptions::Convert(ConvertOptions {
                    format,
                    quality: match format {
                        ConvertFormat::Png | ConvertFormat::Tiff | ConvertFormat::Bmp => None,
                        _ => Some(85),
                    },
                })
            };
            let output = output_spec(settings, &options, true);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::Compress) => {
            let preset = settings.compression_preset;
            let options = if is_media(detected) {
                OperationOptions::MediaCompress(MediaCompressOptions {
                    preset: match preset {
                        CompressionPreset::Fast => MediaPreset::HighQuality,
                        CompressionPreset::Balanced => MediaPreset::Balanced,
                        CompressionPreset::Max => MediaPreset::SmallFile,
                    },
                    custom: None,
                })
            } else {
                OperationOptions::Compress(CompressOptions {
                    mode: CompressionMode::Lossy {
                        quality: match preset {
                            CompressionPreset::Fast => 90,
                            CompressionPreset::Balanced => 80,
                            CompressionPreset::Max => 65,
                        },
                    },
                })
            };
            let output = output_spec(settings, &options, false);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::Compress,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::RemoveMetadata) => {
            let options = OperationOptions::RemoveMetadata;
            let output = output_spec(settings, &options, false);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::RemoveMetadata,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::ExtractAudio) => {
            let options = OperationOptions::ExtractAudio;
            let output = output_spec(settings, &options, true);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractAudio,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::RemoveAudio) => {
            let options = OperationOptions::RemoveAudio;
            let output = output_spec(settings, &options, false);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::RemoveAudio,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::ExtractArchive) => {
            let destination = paths
                .first()
                .and_then(|path| path.parent())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let options = OperationOptions::ExtractArchive(ExtractArchiveOptions { destination });
            let output = output_spec(settings, &options, false);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractArchive,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::CreateArchive) => {
            let options = OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            });
            let output = output_spec(settings, &options, false);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::CreateArchive,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::Merge) => {
            let options = OperationOptions::Merge;
            let output = output_spec(settings, &options, false);
            Ok(JobRequest {
                id: JobId::new(),
                operation: OperationId::Merge,
                inputs,
                output,
                options,
            })
        }
        WheelAction::Tool(OperationId::OrganizePdf) => {
            Err(RequestError::Unsupported("Organize PDF"))
        }
        WheelAction::Tool(OperationId::EditMetadata) => Err(RequestError::MetadataEditor),
        WheelAction::Tool(
            operation @ (OperationId::Convert
            | OperationId::Resize
            | OperationId::Crop
            | OperationId::Rotate
            | OperationId::Trim
            | OperationId::Split
            | OperationId::ExtractPages
            | OperationId::ExtractFrames
            | OperationId::ChangeBitrate
            | OperationId::Inspect
            | OperationId::FindDuplicates
            | OperationId::Rename),
        ) => Err(RequestError::OperationDialog(operation)),
        WheelAction::FileAction(FileManagementAction::Rename) => {
            Err(RequestError::OperationDialog(OperationId::Rename))
        }
        WheelAction::FileAction(_) => Err(RequestError::Unsupported("This file action")),
        WheelAction::More => Err(RequestError::Unsupported("More actions")),
    }
}

/// Output location and collision policy from settings; the filename always
/// follows `<original>_<action>` via [`OperationOptions::output_suffix`].
pub(crate) fn output_spec(
    settings: &Settings,
    options: &OperationOptions,
    use_new_ext: bool,
) -> OutputSpec {
    let location = if settings.output_directory.trim().is_empty() {
        OutputLocation::SameDirectory
    } else {
        OutputLocation::Directory(PathBuf::from(settings.output_directory.trim()))
    };
    let collision = match settings.collision_policy {
        CollisionPolicy::Rename => entropy_core::jobs::CollisionPolicy::AutoRename,
        CollisionPolicy::Skip => entropy_core::jobs::CollisionPolicy::Skip,
    };
    OutputSpec {
        location,
        collision,
        naming: OutputNaming {
            prefix: String::new(),
            suffix: options.output_suffix(),
            use_new_extension: use_new_ext,
        },
    }
}

fn submit(app: &AppHandle, request: JobRequest) {
    if let Err(error) = submit_request(app, request) {
        status_error(app, &error);
    }
}

/// Queue an existing typed request; dialogs retain their inputs on rejection.
pub(crate) fn submit_request(app: &AppHandle, request: JobRequest) -> Result<(), String> {
    let state = app.state::<AppState>();
    let service = state
        .processing
        .lock()
        .expect("processing lock")
        .clone()
        .ok_or("Processing engines are unavailable; reinstall the complete Entropy package")?;
    service.submit(request).map_err(|error| error.to_string())?;
    status_info(app, "Queued");
    Ok(())
}

pub fn status_info(app: &AppHandle, message: &str) {
    let _ = app.emit("status:info", message.to_string());
}

pub fn status_error(app: &AppHandle, message: &str) {
    let _ = app.emit("status:error", message);
    report_error(
        message,
        |title, text| crate::show_error_dialog(app, title, text),
        |text| crate::notifications::notify_error(app, text),
    );
}

// The main WebView is deferred and its listener may not exist. Even a
// successful notification request doesn't mean the OS displayed the toast.
fn report_error(
    message: &str,
    present: impl FnOnce(&'static str, &str),
    notify: impl FnOnce(&str) -> Result<(), String>,
) {
    present("Entropy action failed", message);
    if let Err(error) = notify(message) {
        eprintln!("Entropy action notification error: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_error_requests_a_visible_dialog_even_if_toasts_are_suppressed() {
        for delivery in [Ok(()), Err("Notifications unavailable".to_string())] {
            let mut visible = None;
            report_error(
                "Split is still running.",
                |title, text| visible = Some((title, text.to_owned())),
                |_| delivery,
            );
            let (title, text) = visible.expect("visible error dialog");
            assert!(title.contains("Entropy"));
            assert_eq!(text, "Split is still running.");
        }
    }
}
