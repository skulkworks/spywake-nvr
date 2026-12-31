//! Errors reported by the archive.
use thiserror::Error;

/// Failed storage operation.
#[derive(Debug, Error)]
pub enum Error {
    /// The requested time or export crosses missing footage or a source reset.
    #[error("recording gap")]
    RangeGap,
    /// No eligible picture in this direction within the binding.
    #[error("end of recording range")]
    RangeEnd,
    /// Selected recording was removed before delivery.
    #[error("recording no longer retained")]
    Pruned,
    /// A single MP4 export cannot span different decoder configurations.
    #[error("recording format changed")]
    FormatChange {
        /// Wall time of the first picture in the new configuration: the range before it has one.
        at_us: i64,
    },
    /// The aligned export exceeds the caller's admission limits.
    #[error("export limit exceeded")]
    LimitExceeded,
    /// Filesystem access failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// SQLite rejected the operation.
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    /// MP4 framing is damaged or unsupported.
    #[error(transparent)]
    Media(#[from] crate::mp4::MuxError),
    /// Archive data exceeded the supported integer range.
    #[error(transparent)]
    Integer(#[from] std::num::TryFromIntError),
    /// Invalid numeric field in an archive path.
    #[error(transparent)]
    Number(#[from] std::num::ParseIntError),
    /// Unrepresentable UTC date.
    #[error(transparent)]
    Date(#[from] time::error::ComponentRange),
    /// A path is outside the archive.
    #[error(transparent)]
    Path(#[from] std::path::StripPrefixError),
    /// An operation could not proceed in the current archive state.
    #[error("{0}")]
    State(&'static str),
}

/// Archive operation result.
pub type Result<T> = std::result::Result<T, Error>;
