use uuid::Uuid;

/// Errors returned by the analysis store and sample chunk codec.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A SQLite operation failed.
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    /// A filesystem operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A sample chunk failed validation during encoding or decoding.
    #[error("corrupt sample chunk")]
    BadChunk,
    /// An operation referenced a track that does not exist or has already ended.
    #[error("unknown track {0}")]
    UnknownTrack(Uuid),
    /// The database's schema version is higher than this binary supports.
    #[error("schema version {0} is newer than this server")]
    TooNew(i64),
    /// The database's schema version is lower than this binary's, and the opener may not upgrade it.
    #[error("schema version {0} is older than this server's")]
    TooOld(i64),
    /// A pack file was already sealed and cannot be appended to.
    #[error("pack already sealed")]
    Sealed,
    /// The caller passed a value the store refuses (a range, a count, a name or a path).
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    /// A snapshot named an incident that does not exist.
    #[error("unknown incident {0}")]
    UnknownIncident(Uuid),
    /// The image directory is not the one the store wrote its pictures to (its volume is away, say): a missing file
    /// there is no evidence, so the operation waits ([`crate::AnalysisStore::check_image_volume`]).
    #[error(
        "the image directory {0} is not the one the analysis store wrote its pictures to (is its volume away?)"
    )]
    ImageVolumeAway(std::path::PathBuf),
    /// A snapshot UUID already names other stored content (a snapshot's pictures never change under its UUID).
    #[error("snapshot {0} is already stored with other content")]
    SnapshotChanged(Uuid),
}
