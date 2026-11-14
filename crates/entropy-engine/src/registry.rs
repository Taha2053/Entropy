//! Ordered operation backend registry.

use std::sync::Arc;

use entropy_core::jobs::{JobError, JobRequest, JobResult, JobStatus};

use crate::EngineError;
use crate::bundle::{EngineBundle, EngineKind};
use crate::scheduler::{Backend, JobContext};

/// Ordered backend collection presented to the scheduler as one backend.
///
/// Registration order is significant: specialized backends must precede broad
/// inspection and file-utility backends.
#[derive(Default)]
pub struct BackendRegistry {
    backends: Vec<Arc<dyn Backend>>,
}

impl BackendRegistry {
    /// Private engines needed to provide the complete advertised format inventory.
    /// QPDF is optional because structural PDF optimization has a real in-process
    /// implementation; PDFium is not used by a runtime backend.
    pub const REQUIRED_ENGINES: &[EngineKind] = &[
        EngineKind::Ffmpeg,
        EngineKind::Ffprobe,
        EngineKind::Ghostscript,
        EngineKind::Jpegtran,
        EngineKind::LibreOffice,
        EngineKind::HeifDecoder,
        EngineKind::HeifEncoder,
        EngineKind::Bsdtar,
    ];

    /// Fail initialization rather than offering operations with missing engines.
    /// Resolution only consults paths already verified by `EngineBundle`.
    pub fn require_engines(bundle: &EngineBundle) -> Result<(), EngineError> {
        for &kind in Self::REQUIRED_ENGINES {
            bundle.path(kind)?;
        }
        Ok(())
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<B>(&mut self, backend: B)
    where
        B: Backend + 'static,
    {
        self.backends.push(Arc::new(backend));
    }

    pub fn register_shared(&mut self, backend: Arc<dyn Backend>) {
        self.backends.push(backend);
    }

    pub fn len(&self) -> usize {
        self.backends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.backends.is_empty()
    }

    pub fn backend_for(&self, request: &JobRequest) -> Option<Arc<dyn Backend>> {
        self.backends
            .iter()
            .find(|backend| backend.supports(request))
            .cloned()
    }
}

#[async_trait::async_trait]
impl Backend for BackendRegistry {
    fn supports(&self, request: &JobRequest) -> bool {
        self.backend_for(request).is_some()
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        if let Some(backend) = self.backend_for(&request) {
            return backend.execute(request, context).await;
        }

        JobResult {
            id: request.id,
            status: JobStatus::Failed,
            outputs: Vec::new(),
            errors: vec![JobError::UnsupportedOperation {
                operation: request.operation,
                path: request.inputs.first().cloned().unwrap_or_default(),
            }],
            duration_ms: 0,
            size_delta: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use entropy_core::capabilities::OperationId;
    use entropy_core::jobs::{
        CollisionPolicy, JobId, OperationOptions, OutputLocation, OutputNaming, OutputSpec,
    };
    use tokio_util::sync::CancellationToken;

    use super::*;

    struct NeverBackend;

    #[async_trait::async_trait]
    impl Backend for NeverBackend {
        fn supports(&self, _request: &JobRequest) -> bool {
            false
        }

        async fn execute(&self, request: JobRequest, _context: JobContext) -> JobResult {
            unreachable!("unsupported backend must not execute: {}", request.id)
        }
    }

    fn request() -> JobRequest {
        JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![PathBuf::from("input.bin")],
            options: OperationOptions::Inspect,
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
        }
    }

    #[tokio::test]
    async fn unsupported_request_returns_structured_failure() {
        let mut registry = BackendRegistry::new();
        registry.register(NeverBackend);
        let request = request();
        let id = request.id;
        let (progress, _rx) = tokio::sync::mpsc::channel(64);
        let context = JobContext::new(CancellationToken::new(), progress);

        let result = registry.execute(request, context).await;

        assert_eq!(result.id, id);
        assert_eq!(result.status, JobStatus::Failed);
        assert!(matches!(
            result.errors.as_slice(),
            [JobError::UnsupportedOperation {
                operation: OperationId::Inspect,
                ..
            }]
        ));
    }

    #[test]
    fn missing_required_engine_fails_initialization() {
        let fixture = crate::bundle::test_fixture::NativeBundle::new(
            EngineKind::Ffmpeg,
            std::path::Path::new("/usr/bin/true"),
        );
        let bundle = fixture.open();
        assert!(BackendRegistry::require_engines(&bundle).is_err());
    }
}
