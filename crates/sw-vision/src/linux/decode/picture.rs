//! The planes of a decoded picture, read out of the card's memory when somebody first looks at them.

use super::Decoded;
use super::nv12::Nv12;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Pictures that could not be read out of the card's memory, in this process.
static UNREADABLE_READS: AtomicU64 = AtomicU64::new(0);

/// Count, across the whole process, of decoder pictures that could not be read out of the graphics card's memory when
/// they were looked at, and gave video-range black instead. Only full-size pictures are read that late (an analysis
/// picture is read before `decode` returns it), so this stays 0 unless a card fails.
pub fn unreadable_reads() -> u64 {
    UNREADABLE_READS.load(Ordering::Relaxed)
}

/// Where a decoder picture's planes are.
///
/// A camera with tiles gets a full-size picture beside every analysis picture, and most are let go without a look. At 4K
/// reading one takes ten times as long as everything else about it, so it is read when a detector run wants it, once.
pub(crate) struct DecodedPicture {
    planes: OnceLock<Option<Nv12>>,
    /// What `planes` are read from, gone once they are: the card's memory goes back to the decoder then.
    unread: Mutex<Option<Decoded>>,
    full_range: bool,
    /// The decoder's live-picture token.
    _live: Option<Arc<()>>,
}

impl DecodedPicture {
    /// A picture in memory, holding its decoder's token until it is dropped if it counts as one of its live pictures.
    pub(super) fn ready(planes: Nv12, live: Option<Arc<()>>) -> Self {
        Self {
            planes: OnceLock::from(Some(planes)),
            unread: Mutex::new(None),
            full_range: false,
            _live: live,
        }
    }

    /// A picture to be read when it is looked at. `full_range` samples are brought to video range then.
    pub(super) fn unread(picture: Decoded, full_range: bool) -> Self {
        Self {
            planes: OnceLock::new(),
            unread: Mutex::new(Some(picture)),
            full_range,
            _live: None,
        }
    }

    /// The packed luma and chroma planes, or `None` if they could not be read.
    pub(crate) fn planes(&self) -> Option<(&[u8], &[u8])> {
        let read = || {
            let unread = self
                .unread
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()?;
            let Ok(planes) = unread.read() else {
                UNREADABLE_READS.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            let mut planes = planes.into_owned();
            if self.full_range {
                planes.limit_range();
            }
            Some(planes)
        };
        let planes = self.planes.get_or_init(read).as_ref()?;
        Some((&planes.y, &planes.uv))
    }
}
