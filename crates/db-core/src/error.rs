use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum Error {
    #[error("validation: {0}")]
    Validation(String),
    #[error("denied")]
    Denied,
    /// Refused before any of it ran, so sending it again is safe.
    #[error("busy; retry after {retry_after_ms} ms")]
    Busy { retry_after_ms: u64 },
    #[error("not found")]
    NotFound,
    #[error("constraint violation")]
    Constraint,
    #[error("serialization conflict; retry a new transaction")]
    Conflict,
    #[error("snapshot expired")]
    SnapshotExpired,
    #[error("resource limit: {0}")]
    ResourceLimit(String),
    #[error("MIXED_DURABILITY_WRITE")]
    MixedDurability,
    #[error("volatile-derived durable effect requires explicit export")]
    VolatilePersistence,
    #[error("transaction failed; roll back before continuing")]
    TransactionFailed,
    #[error("storage unavailable")]
    StorageUnavailable,
    #[error("corruption; restore from a verified backup")]
    Corruption,
    #[error("commit outcome unknown; reconcile request receipt")]
    CommitUnknown,
    #[error("object upload outcome unknown; writes stopped; reconcile storage before reopening")]
    UploadUnknown,
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("request ID reused with a different request")]
    RequestMismatch,
    #[error("receipt expired or outcome uncertain; do not replay automatically")]
    ReceiptExpired,
    #[error("cancelled")]
    Cancelled,
}

impl From<crate::storage::StorageError> for Error {
    fn from(error: crate::storage::StorageError) -> Self {
        match error {
            crate::storage::StorageError::Corruption(_) => Self::Corruption,
            crate::storage::StorageError::CommitUnknown => Self::CommitUnknown,
            _ => Self::StorageUnavailable,
        }
    }
}
