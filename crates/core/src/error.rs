use thiserror::Error;

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("libvirt error: {0}")]
    Libvirt(#[from] virt::error::Error),

    #[error("backend worker disconnected")]
    WorkerDisconnected,

    #[error("VM '{0}' not found")]
    VmNotFound(String),

    #[error("XML error: {0}")]
    Xml(String),

    #[error("validation failed: {0}")]
    Validation(String),

    #[error("graphics unavailable: {0}")]
    GraphicsUnavailable(String),

    #[error("{0}")]
    Storage(#[from] crate::storage::StorageDirError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}
