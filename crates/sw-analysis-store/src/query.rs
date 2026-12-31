use crate::area::{Reached, row_of};
use crate::{
    Area, IncidentRow, RunId, SampleRow, StoreError, StoreReader, StoredSubject, TrackRow,
    decode_chunk,
};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, params_from_iter,
    types::{Type, Value},
};
use std::collections::{BTreeMap, BTreeSet};
use sw_geom::{Rect, Us};
use uuid::Uuid;

const ONE_HOUR_US: Us = 3_600_000_000;
const ONE_DAY_US: Us = 86_400_000_000;
const MAX_INCIDENT_LIMIT: u32 = 500;

/// The longest range one [`StoreReader::camera_samples`] call reads, µs: a recorded lane reads 10 s at a time, and a
/// longer range is read only this far (its `through_us` says where the next read starts).
pub const CAMERA_SAMPLES_SPAN_US: Us = 10_000_000;

/// The candidate tracks of a [`StoreReader::camera_samples`] read: the camera's live-run tracks overlapping the range,
/// from `tracks_camera_last`, in no particular order.
const CAMERA_SAMPLES_TRACKS_SQL: &str = "SELECT t.id, t.uuid, t.class, t.end_us
     FROM tracks t
     JOIN runs r ON r.id = t.run
     WHERE t.camera = ?1
       AND t.last_us >= ?2
       AND t.start_us < ?3
       AND r.kind = 'live'";

/// One candidate track's chunks that may hold samples in `[?2, ?3)`, in time order, from the chunks' primary key.
const CAMERA_SAMPLES_CHUNKS_SQL: &str = "SELECT start_us, count, data
     FROM sample_chunks
     WHERE track = ?1
       AND end_us >= ?2
       AND start_us < ?3
     ORDER BY start_us ASC";

const ACTIVE_TRACKS_ENDED_SQL: &str =
    "SELECT t.id, t.uuid, t.run, t.camera, t.class, t.start_us, t.last_us, t.end_us,
        t.end_reason, t.confirmed_us, t.moved_us, t.stationary_since_us,
        t.max_confidence, t.samples, r.uuid, r.model, t.counted_us
 FROM tracks t
 JOIN runs r ON r.id = t.run
 WHERE t.camera = ?1
   AND t.last_us >= ?2
   AND t.end_us IS NOT NULL
   AND t.end_us >= ?2
   AND t.start_us < ?2
   AND r.kind = 'live'";

const ACTIVE_TRACKS_OPEN_SQL: &str =
    "SELECT t.id, t.uuid, t.run, t.camera, t.class, t.start_us, t.last_us, t.end_us,
        t.end_reason, t.confirmed_us, t.moved_us, t.stationary_since_us,
        t.max_confidence, t.samples, r.uuid, r.model, t.counted_us
 FROM tracks t INDEXED BY tracks_open
 JOIN runs r ON r.id = t.run
 WHERE t.end_us IS NULL
   AND t.camera = ?1
   AND t.start_us < ?2
   AND r.kind = 'live'";

/// The kinds a query that names none reads: what the server's own analysis finds.
const OWN_KINDS: [&str; 2] = ["object", "motion"];

/// How long the longest closed incident of kind `?1` lasted, and the start of the oldest open one ([`overlap_floor`]).
const OVERLAP_FLOOR_SQL: &str = "SELECT
     (SELECT CAST(max(end_us - start_us) AS INTEGER) FROM incidents INDEXED BY incidents_length
      WHERE kind = ?1 AND end_us IS NOT NULL),
     (SELECT min(start_us) FROM incidents INDEXED BY incidents_open
      WHERE kind = ?1 AND end_us IS NULL)";

/// The live-run incidents of camera `?1` and kind `?2` or `?3` that overlap `[?6, ?5)`, none of which starts before `?4`.
const RELATED_SQL: &str = "SELECT i.uuid
     FROM incidents i INDEXED BY incidents_camera_start
     JOIN runs r ON r.id = i.run
     WHERE r.kind = 'live'
       AND i.camera = ?1
       AND i.kind IN (?2, ?3)
       AND i.start_us >= ?4
       AND i.start_us < ?5
       AND (i.end_us IS NULL OR i.end_us > ?6)
     ORDER BY i.start_us ASC, i.id ASC";

/// Maximum number of time buckets [`StoreReader::activity`] will compute in a single query.
pub const MAX_ACTIVITY_BUCKETS: usize = 2_000;

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// A stored track together with its run metadata and zone entry times.
///
/// `row.samples` is the store's count of stored samples, not the caller's.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackRecord {
    /// Stored track row from the `tracks` table.
    pub row: TrackRow,
    /// Stable UUID of the analysis run that produced this track.
    pub run_uuid: Uuid,
    /// `(zone, entered_us)` pairs for every zone the track entered, ordered by zone name ascending.
    pub zones: Vec<(String, Us)>,
    /// Model identifier (`name@version`) of the analysis run.
    pub model: String,
}

/// A stored incident together with metadata for its newest snapshot, if present.
#[derive(Clone, Debug, PartialEq)]
pub struct IncidentRecord {
    /// Stored incident row from the `incidents` table with its linked tracks, classes and zones.
    pub row: IncidentRow,
    /// Capture timestamp of the incident's newest snapshot, or `None` if no snapshot row exists.
    pub snapshot_at_us: Option<Us>,
    /// Available stored image widths for the newest snapshot, ordered ascending.
    pub snapshot_widths: Vec<u16>,
    /// The newest snapshot's subject crop, or `None` when it has none.
    pub snapshot_subject: Option<StoredSubject>,
    /// UUIDs of overlapping live-run incidents of the same camera linking `camera` incidents with
    /// `object` and `motion` incidents, ordered by `(start_us, id)`.
    pub related: Vec<Uuid>,
    /// When and by which model it was found, for one that a second look at kept video added.
    pub found_later: Option<crate::FoundLater>,
    /// The first moment something reached the area that was asked for ([`IncidentQuery::area`]); `None` without one.
    pub area_us: Option<Us>,
}

/// One stored sample of a camera's track, as [`StoreReader::camera_samples`] returns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraSample {
    /// UUID of the track the sample belongs to.
    pub track: Uuid,
    /// The track's class code.
    pub class: u16,
    /// The stored sample.
    pub sample: SampleRow,
}

/// A track of the camera's live runs that overlaps the range of a [`StoreReader::camera_samples`]
/// read (`last_us >= start_us` and `start_us < end_us`), whether or not it has a sample there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampledTrack {
    /// UUID of the track.
    pub track: Uuid,
    /// The track's class code.
    pub class: u16,
    /// The track's end (its newest sent sample once it ended), or `None` while it is open.
    pub end_us: Option<Us>,
}

/// The answer of [`StoreReader::camera_samples`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CameraSamples {
    /// Every stored sample in `[start_us, through_us)`, ordered by `(at_us, track)`.
    pub samples: Vec<CameraSample>,
    /// Every track that overlaps the requested range, ordered by its database row.
    pub tracks: Vec<SampledTrack>,
    /// Where the samples stop being complete: the requested `end_us`, or earlier when `limit`
    /// cut the read short.
    pub through_us: Us,
}

/// A [`CameraSample`] ordered by `(at_us, track)`.
struct ByTime(CameraSample);
impl ByTime {
    fn key(&self) -> (Us, Uuid) {
        (self.0.sample.at_us, self.0.track)
    }
}
impl PartialEq for ByTime {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for ByTime {}
impl PartialOrd for ByTime {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ByTime {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// Opaque keyset pagination position in `(start_us, id)` order for [`StoreReader::incidents`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// `start_us` of the boundary incident.
    pub start_us: Us,
    /// Database row identifier of the boundary incident.
    pub id: i64,
}

impl Cursor {
    /// Encodes the cursor as 22 characters of unpadded URL-safe base64 over the 16 big-endian
    /// bytes of `(start_us, id)`.
    pub fn encode(self) -> String {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&self.start_us.to_be_bytes());
        raw[8..16].copy_from_slice(&self.id.to_be_bytes());

        let mut out = String::with_capacity(22);
        let (triples, rem) = raw.as_chunks::<3>();
        for &[a, b, c] in triples {
            push_b64(&mut out, a >> 2);
            push_b64(&mut out, ((a & 0x03) << 4) | (b >> 4));
            push_b64(&mut out, ((b & 0x0f) << 2) | (c >> 6));
            push_b64(&mut out, c & 0x3f);
        }
        if let &[last] = rem {
            push_b64(&mut out, last >> 2);
            push_b64(&mut out, (last & 0x03) << 4);
        }
        out
    }

    /// Decodes a cursor previously produced by [`Cursor::encode`].
    ///
    /// Accepts 22 characters of unpadded URL-safe base64 (or 24 characters with trailing `==`
    /// padding) and rejects any other length, non-alphabet byte, or non-zero trailing pad bits.
    pub fn decode(text: &str) -> Option<Cursor> {
        let stripped = match text.len() {
            22 => text.as_bytes(),
            24 => text.strip_suffix("==")?.as_bytes(),
            _ => return None,
        };
        let encoded: &[u8; 22] = stripped.try_into().ok()?;
        let mut sextets = [0u8; 22];
        for (dst, &src) in sextets.iter_mut().zip(encoded.iter()) {
            *dst = decode_b64_byte(src)?;
        }
        // The last byte uses 2 bits from sextets[21] (high bits); its low 4 bits must be zero.
        if sextets[21] & 0x0f != 0 {
            return None;
        }

        let mut raw = [0u8; 16];
        let (quads, tail) = sextets.as_chunks::<4>();
        for (i, &[s0, s1, s2, s3]) in quads.iter().enumerate() {
            let base = i * 3;
            if let Some(slot) = raw.get_mut(base..base + 3) {
                slot[0] = (s0 << 2) | (s1 >> 4);
                slot[1] = (s1 << 4) | (s2 >> 2);
                slot[2] = (s2 << 6) | s3;
            }
        }
        if let &[s20, s21] = tail {
            raw[15] = (s20 << 2) | (s21 >> 4);
        }

        let start_bytes: [u8; 8] = raw[0..8].try_into().ok()?;
        let id_bytes: [u8; 8] = raw[8..16].try_into().ok()?;
        Some(Cursor {
            start_us: i64::from_be_bytes(start_bytes),
            id: i64::from_be_bytes(id_bytes),
        })
    }
}

/// Filter and pagination parameters for [`StoreReader::incidents`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IncidentQuery {
    /// Camera identifiers to include; empty matches all cameras.
    pub cameras: Vec<String>,
    /// Class codes to include, by [`sw_geom::list_covers_class`]: a top-level code matches that class and its
    /// kinds, and vehicle matches riders too. Empty matches all classes (including incidents without class rows).
    pub classes: Vec<u16>,
    /// Zone names to include; empty matches incidents with or without zones.
    pub zones: Vec<String>,
    /// Incident kinds to include; empty matches `"object"` and `"motion"`.
    pub kinds: Vec<String>,
    /// Inclusive lower bound of the overlap window `[start_us, end_us)`; open incidents end at
    /// `+infinity`.
    pub start_us: Option<Us>,
    /// Exclusive upper bound of the overlap window `[start_us, end_us)`.
    pub end_us: Option<Us>,
    /// When `true`, orders by `(start_us, id)` ascending; when `false`, descending.
    pub ascending: bool,
    /// Maximum page size in `1..=500`. Zero (as produced by [`Default::default`]) defaults to
    /// `500`, and values above `500` are clamped to `500`.
    pub limit: u32,
    /// Pagination cursor returned by the previous page.
    pub cursor: Option<Cursor>,
    /// Optional analysis run to query; `None` queries live runs only.
    pub run: Option<RunId>,
    /// An area something has to have reached during the incident, a track of `classes` when there are any
    /// ([`crate::area`]). Only means something for one camera.
    pub area: Option<Area>,
}

/// Aggregated incident counts and active durations for one time bucket in [`StoreReader::activity`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bucket {
    /// Number of matching incidents whose range overlaps this bucket.
    pub count: u32,
    /// Number of matching incidents per top-level class code, by [`sw_geom::counted_under`]: a rider counts under
    /// person and under vehicle. Each incident is counted at most once per top-level class.
    pub by_class: BTreeMap<u16, u32>,
    /// Number of matching incidents per class code they hold (car, truck, cyclist), each incident once per code.
    pub by_type: BTreeMap<u16, u32>,
    /// Length in microseconds of this bucket's overlap with the union of
    /// `[activity_start_us, activity_end_us]` across the camera's matching `"object"` incidents.
    pub active_us: u64,
    /// Length in microseconds of this bucket's overlap with the union of
    /// `[activity_start_us, activity_end_us]` across the camera's matching `"motion"` incidents.
    pub motion_us: u64,
}

/// Filter and bucket parameters for [`StoreReader::activity`].
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityQuery {
    /// Cameras to return in query order; empty returns every camera with matching incidents in
    /// sorted camera-name order.
    pub cameras: Vec<String>,
    /// Class codes to include, as in [`IncidentQuery::classes`]. Empty matches all.
    pub classes: Vec<u16>,
    /// Zone names to include; empty matches all.
    pub zones: Vec<String>,
    /// Incident kinds to include; empty matches `"object"` and `"motion"`.
    pub kinds: Vec<String>,
    /// Inclusive start of the queried range in microseconds.
    pub start_us: Us,
    /// Exclusive end of the queried range in microseconds.
    pub end_us: Us,
    /// Width of each bucket in microseconds.
    pub resolution_us: Us,
    /// Reference timestamp in microseconds where open incidents' ranges end.
    pub now_us: Us,
    /// An area to have reached, as in [`IncidentQuery::area`].
    pub area: Option<Area>,
}

/// Incident counts for one local calendar day in [`StoreReader::activity_days`].
#[derive(Clone, Debug, PartialEq)]
pub struct DayCounts {
    /// Local calendar date in the queried time zone.
    pub date: Date,
    /// Instant of local midnight at the start of `date`, in microseconds.
    pub start_us: Us,
    /// Instant of local midnight at the start of the following day, in microseconds.
    pub end_us: Us,
    /// Total matching incidents whose `start_us` falls in `[start_us, end_us)`.
    pub count: u32,
    /// Matching incident counts per top-level class code, as in [`Bucket::by_class`].
    pub by_class: BTreeMap<u16, u32>,
    /// Matching incident counts per class code, as in [`Bucket::by_type`].
    pub by_type: BTreeMap<u16, u32>,
    /// Matching incident counts per camera identifier.
    pub by_camera: BTreeMap<String, u32>,
}

impl StoreReader {
    /// Looks up a single track by UUID, across live and replay runs.
    ///
    /// Returns `Ok(None)` when no track with `id` exists. Zone entries in [`TrackRecord::zones`]
    /// are ordered by zone name ascending.
    pub fn track(&self, id: Uuid) -> Result<Option<TrackRecord>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT t.id, t.uuid, t.run, t.camera, t.class, t.start_us, t.last_us, t.end_us,
                        t.end_reason, t.confirmed_us, t.moved_us, t.stationary_since_us,
                        t.max_confidence, t.samples, r.uuid, r.model, t.counted_us
                 FROM tracks t
                 JOIN runs r ON r.id = t.run
                 WHERE t.uuid = ?1",
            )?;
            let found = stmt
                .query_row([id.as_bytes().as_slice()], read_track_base)
                .optional()?;
            let Some((track_id, mut record)) = found else {
                return Ok(None);
            };
            record.zones = load_track_zones(tx, track_id)?;
            Ok(Some(record))
        })
    }

    /// Looks up a single track by UUID (across live and replay runs) together with up to `limit`
    /// of its earliest stored samples in `[start_us, last_us]`, all inside one read transaction.
    ///
    /// Chunks are scanned in ascending `start_us` order and decoding stops as soon as `limit`
    /// samples have been collected, leaving later chunks untouched. Returns `Ok(None)` when no
    /// track with `id` exists, and `Ok(Some((record, Vec::new())))` when `limit == 0` or
    /// `start_us > record.row.last_us`.
    pub fn track_with_samples(
        &self,
        id: Uuid,
        start_us: Us,
        limit: usize,
    ) -> Result<Option<(TrackRecord, Vec<SampleRow>)>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT t.id, t.uuid, t.run, t.camera, t.class, t.start_us, t.last_us, t.end_us,
                        t.end_reason, t.confirmed_us, t.moved_us, t.stationary_since_us,
                        t.max_confidence, t.samples, r.uuid, r.model, t.counted_us
                 FROM tracks t
                 JOIN runs r ON r.id = t.run
                 WHERE t.uuid = ?1",
            )?;
            let found = stmt
                .query_row([id.as_bytes().as_slice()], read_track_base)
                .optional()?;
            let Some((track_id, mut record)) = found else {
                return Ok(None);
            };
            record.zones = load_track_zones(tx, track_id)?;

            let end_us = record.row.last_us;
            if limit == 0 || start_us > end_us {
                return Ok(Some((record, Vec::new())));
            }

            let mut samples = Vec::new();
            let mut chunk_stmt = tx.prepare_cached(
                "SELECT start_us, count, data
                 FROM sample_chunks
                 WHERE track = ?1
                   AND end_us >= ?2
                   AND start_us <= ?3
                 ORDER BY start_us ASC",
            )?;
            let mut rows = chunk_stmt.query(rusqlite::params![track_id, start_us, end_us])?;
            while samples.len() < limit
                && let Some(row) = rows.next()?
            {
                let chunk_start: Us = row.get(0)?;
                let count = read_chunk_count(row, 1)?;
                let data: Vec<u8> = row.get(2)?;
                for sample in decode_chunk(chunk_start, count, &data)? {
                    if sample.at_us >= start_us && sample.at_us <= end_us {
                        samples.push(sample);
                        if samples.len() == limit {
                            break;
                        }
                    }
                }
            }
            Ok(Some((record, samples)))
        })
    }

    /// Reads stored samples of track `id` (across live and replay runs), optionally clipped to
    /// the inclusive range `[start_us, end_us]`.
    ///
    /// Returns an empty vector if no track with `id` exists, if the track has no samples in
    /// range, or if `range` has `start_us > end_us`.
    pub fn track_samples(
        &self,
        id: Uuid,
        range: Option<(Us, Us)>,
    ) -> Result<Vec<SampleRow>, StoreError> {
        if let Some((start_us, end_us)) = range
            && start_us > end_us
        {
            return Ok(Vec::new());
        }

        let mut samples = Vec::new();
        match range {
            None => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT sc.start_us, sc.count, sc.data
                     FROM sample_chunks sc
                     JOIN tracks t ON t.id = sc.track
                     WHERE t.uuid = ?1
                     ORDER BY sc.start_us ASC",
                )?;
                let mut rows = stmt.query([id.as_bytes().as_slice()])?;
                while let Some(row) = rows.next()? {
                    let chunk_start: Us = row.get(0)?;
                    let count = read_chunk_count(row, 1)?;
                    let data: Vec<u8> = row.get(2)?;
                    samples.extend(decode_chunk(chunk_start, count, &data)?);
                }
            }
            Some((start_us, end_us)) => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT sc.start_us, sc.count, sc.data
                     FROM sample_chunks sc
                     JOIN tracks t ON t.id = sc.track
                     WHERE t.uuid = ?1
                       AND sc.end_us >= ?2
                       AND sc.start_us <= ?3
                     ORDER BY sc.start_us ASC",
                )?;
                let mut rows = stmt.query(rusqlite::params![
                    id.as_bytes().as_slice(),
                    start_us,
                    end_us
                ])?;
                while let Some(row) = rows.next()? {
                    let chunk_start: Us = row.get(0)?;
                    let count = read_chunk_count(row, 1)?;
                    let data: Vec<u8> = row.get(2)?;
                    for sample in decode_chunk(chunk_start, count, &data)? {
                        if sample.at_us >= start_us && sample.at_us <= end_us {
                            samples.push(sample);
                        }
                    }
                }
            }
        }
        Ok(samples)
    }

    /// Every track of the camera's live runs with a sample in `[start_us, end_us]`, unconfirmed
    /// included, with its samples in the range when `samples` is true. `end_us - start_us` is at
    /// most one hour.
    ///
    /// Returns an empty vector when `end_us < start_us`. If `end_us - start_us` exceeds one hour
    /// (3,600,000,000 µs), the upper bound is clamped to `start_us + 3,600,000,000` (saturating).
    /// Returned tracks are ordered by `(start_us, id)` ascending. The `tracks_camera_last` index
    /// scan is bounded on the lower side (`last_us >= start_us`).
    pub fn camera_tracks(
        &self,
        camera: &str,
        start_us: Us,
        end_us: Us,
        samples: bool,
    ) -> Result<Vec<(TrackRecord, Vec<SampleRow>)>, StoreError> {
        if end_us < start_us {
            return Ok(Vec::new());
        }
        let effective_end = start_us.saturating_add(ONE_HOUR_US).min(end_us);

        self.with_read_tx(|tx| {
            let mut candidates = Vec::new();
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT t.id, t.uuid, t.run, t.camera, t.class, t.start_us, t.last_us, t.end_us,
                            t.end_reason, t.confirmed_us, t.moved_us, t.stationary_since_us,
                            t.max_confidence, t.samples, r.uuid, r.model, t.counted_us
                     FROM tracks t
                     JOIN runs r ON r.id = t.run
                     WHERE t.camera = ?1
                       AND r.kind = 'live'
                       AND t.last_us >= ?2
                       AND t.start_us <= ?3
                       AND EXISTS (
                           SELECT 1 FROM sample_chunks sc
                           WHERE sc.track = t.id
                             AND sc.end_us >= ?2
                             AND sc.start_us <= ?3
                       )
                     ORDER BY t.start_us ASC, t.id ASC",
                )?;
                let mut rows = stmt.query(rusqlite::params![camera, start_us, effective_end])?;
                while let Some(row) = rows.next()? {
                    candidates.push(read_track_base(row)?);
                }
            }

            let mut out = Vec::with_capacity(candidates.len());
            let mut chunk_stmt = tx.prepare_cached(
                "SELECT start_us, end_us, count, data
                 FROM sample_chunks
                 WHERE track = ?1
                   AND end_us >= ?2
                   AND start_us <= ?3
                 ORDER BY start_us ASC",
            )?;

            for (track_id, mut record) in candidates {
                let mut rows =
                    chunk_stmt.query(rusqlite::params![track_id, start_us, effective_end])?;
                if samples {
                    let mut clipped = Vec::new();
                    while let Some(row) = rows.next()? {
                        let chunk_start: Us = row.get(0)?;
                        let count = read_chunk_count(row, 2)?;
                        let data: Vec<u8> = row.get(3)?;
                        for sample in decode_chunk(chunk_start, count, &data)? {
                            if sample.at_us >= start_us && sample.at_us <= effective_end {
                                clipped.push(sample);
                            }
                        }
                    }
                    if clipped.is_empty() {
                        continue;
                    }
                    record.zones = load_track_zones(tx, track_id)?;
                    out.push((record, clipped));
                } else {
                    let mut has_sample = false;
                    while let Some(row) = rows.next()? {
                        let chunk_start: Us = row.get(0)?;
                        let chunk_end: Us = row.get(1)?;
                        if chunk_start >= start_us || chunk_end <= effective_end {
                            has_sample = true;
                            break;
                        }
                        let count = read_chunk_count(row, 2)?;
                        let data: Vec<u8> = row.get(3)?;
                        if decode_chunk(chunk_start, count, &data)?
                            .into_iter()
                            .any(|s| s.at_us >= start_us && s.at_us <= effective_end)
                        {
                            has_sample = true;
                            break;
                        }
                    }
                    if !has_sample {
                        continue;
                    }
                    record.zones = load_track_zones(tx, track_id)?;
                    out.push((record, Vec::new()));
                }
            }

            Ok(out)
        })
    }

    /// Tracks of the camera's live runs alive at `at_us` (`start_us < at_us`, `end_us` null or at
    /// least `at_us`), each with its last stored sample before `at_us`: what a recorded lane
    /// draws at the start of its range.
    ///
    /// Finds candidates with two bounded lookups (ended tracks via `tracks_camera_last` with
    /// `last_us >= at_us` and open tracks via `tracks_open`), then orders them by `(start_us, id)`
    /// ascending. Tracks with no stored sample strictly before `at_us` are omitted.
    pub fn active_tracks_before(
        &self,
        camera: &str,
        at_us: Us,
    ) -> Result<Vec<(TrackRecord, SampleRow)>, StoreError> {
        self.with_read_tx(|tx| {
            let mut candidates = Vec::new();
            {
                let mut stmt = tx.prepare_cached(ACTIVE_TRACKS_ENDED_SQL)?;
                let mut rows = stmt.query(rusqlite::params![camera, at_us])?;
                while let Some(row) = rows.next()? {
                    candidates.push(read_track_base(row)?);
                }
            }
            {
                let mut stmt = tx.prepare_cached(ACTIVE_TRACKS_OPEN_SQL)?;
                let mut rows = stmt.query(rusqlite::params![camera, at_us])?;
                while let Some(row) = rows.next()? {
                    candidates.push(read_track_base(row)?);
                }
            }
            candidates.sort_by_key(|(id, record)| (record.row.start_us, *id));

            let mut chunk_stmt = tx.prepare_cached(
                "SELECT start_us, count, data
                 FROM sample_chunks
                 WHERE track = ?1 AND start_us < ?2
                 ORDER BY start_us DESC
                 LIMIT 1",
            )?;

            let mut out = Vec::with_capacity(candidates.len());
            for (track_id, mut record) in candidates {
                let chunk: Option<(Us, usize, Vec<u8>)> = chunk_stmt
                    .query_row(rusqlite::params![track_id, at_us], |r| {
                        Ok((r.get(0)?, read_chunk_count(r, 1)?, r.get(2)?))
                    })
                    .optional()?;
                let Some((chunk_start, count, data)) = chunk else {
                    continue;
                };
                let decoded = decode_chunk(chunk_start, count, &data)?;
                let Some(last_before) = decoded.into_iter().rfind(|s| s.at_us < at_us) else {
                    continue;
                };
                record.zones = load_track_zones(tx, track_id)?;
                out.push((record, last_before));
            }

            Ok(out)
        })
    }

    /// The stored samples of the camera's live-run tracks in `[start_us, end_us)`, ordered by
    /// `(at_us, track)`, at most `limit` of them: what a recorded lane sends for one stretch of its
    /// range. Replay runs are never read.
    ///
    /// When more than `limit` samples lie in the range, the earliest are returned and
    /// [`CameraSamples::through_us`] is the time of the first sample left out, so every sample
    /// before it is returned and the next read starts there. When more than `limit` samples share
    /// the first time, `limit` of them (the lowest track UUIDs) are returned and `through_us` is
    /// that time plus one, so a reader always moves on. Otherwise `through_us` is `end_us`.
    ///
    /// A range longer than [`CAMERA_SAMPLES_SPAN_US`] is read only that far: `end_us` is taken
    /// as `start_us + CAMERA_SAMPLES_SPAN_US`, and `through_us` is at most that.
    ///
    /// Memory is bounded by `limit`, one decoded chunk (at most 256 samples) and the list of
    /// tracks overlapping the (at most `CAMERA_SAMPLES_SPAN_US` long) range: chunks are decoded one
    /// at a time into a heap of at most `limit + 1` samples, and once the heap has cut, no chunk
    /// starting after the cut is read. Candidates come from the `tracks_camera_last` index
    /// (`last_us >= start_us`), as for [`StoreReader::camera_tracks`]; `tracks` is in UUID order.
    ///
    /// Returns no samples, no tracks and `through_us == start_us` when `end_us <= start_us` or
    /// `limit == 0`.
    pub fn camera_samples(
        &self,
        camera: &str,
        start_us: Us,
        end_us: Us,
        limit: usize,
    ) -> Result<CameraSamples, StoreError> {
        let mut out = CameraSamples {
            samples: Vec::new(),
            tracks: Vec::new(),
            through_us: start_us,
        };
        if end_us <= start_us || limit == 0 {
            return Ok(out);
        }
        let end_us = end_us.min(start_us.saturating_add(CAMERA_SAMPLES_SPAN_US));
        self.with_read_tx(|tx| {
            let mut candidates = Vec::new();
            {
                let mut stmt = tx.prepare_cached(CAMERA_SAMPLES_TRACKS_SQL)?;
                let mut rows = stmt.query(rusqlite::params![camera, start_us, end_us])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    candidates.push((
                        id,
                        SampledTrack {
                            track: read_uuid(row, 1)?,
                            class: read_u16(row, 2)?,
                            end_us: row.get(3)?,
                        },
                    ));
                }
            }
            let mut chunk_stmt = tx.prepare_cached(CAMERA_SAMPLES_CHUNKS_SQL)?;
            let mut kept: std::collections::BinaryHeap<ByTime> =
                std::collections::BinaryHeap::with_capacity(limit.saturating_add(1).min(4096));
            // The time of the earliest sample left out, if any was.
            let mut cut: Option<Us> = None;
            for (track_id, track) in &candidates {
                // Nothing after the cut is kept, so no chunk starting after it is read.
                let upto = cut.map_or(end_us, |c| c.saturating_add(1));
                let mut rows = chunk_stmt.query(rusqlite::params![track_id, start_us, upto])?;
                while let Some(row) = rows.next()? {
                    let chunk_start: Us = row.get(0)?;
                    if cut.is_some_and(|c| chunk_start > c) {
                        break;
                    }
                    let count = read_chunk_count(row, 1)?;
                    let data: Vec<u8> = row.get(2)?;
                    for sample in decode_chunk(chunk_start, count, &data)? {
                        if sample.at_us < start_us
                            || sample.at_us >= end_us
                            || cut.is_some_and(|c| sample.at_us > c)
                        {
                            continue;
                        }
                        kept.push(ByTime(CameraSample {
                            track: track.track,
                            class: track.class,
                            sample,
                        }));
                        if kept.len() > limit
                            && let Some(ByTime(late)) = kept.pop()
                        {
                            cut = Some(cut.map_or(late.sample.at_us, |c| c.min(late.sample.at_us)));
                        }
                    }
                }
            }
            let mut samples = kept.into_sorted_vec();
            out.through_us = match cut {
                None => end_us,
                Some(c) if samples.first().is_some_and(|s| s.0.sample.at_us < c) => {
                    samples.retain(|s| s.0.sample.at_us < c);
                    c
                }
                // More than `limit` samples at the first time: keep the `limit` the heap kept there.
                Some(c) => c.saturating_add(1),
            };
            out.samples = samples.into_iter().map(|s| s.0).collect();
            out.tracks = candidates.into_iter().map(|(_, t)| t).collect();
            out.tracks.sort_by_key(|t| t.track);
            Ok(out)
        })
    }

    /// Looks up a single incident by UUID, across live and replay runs.
    ///
    /// Returns `Ok(None)` when no incident with `id` exists.
    pub fn incident(&self, id: Uuid) -> Result<Option<IncidentRecord>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT i.id, i.uuid, i.run, i.camera, i.kind, i.start_us, i.end_us,
                        i.activity_start_us, i.activity_end_us, i.snapshot_uuid,
                        i.motion_peak, i.motion_grid, i.end_reason,
                        s.id, s.at_us, i.detector_ran,
                        lo.x, lo.y, lo.w, lo.h, lo.with_person,
                        i.camera_kind, i.topic
                 FROM incidents i
                 LEFT JOIN snapshots s ON s.uuid = i.snapshot_uuid
                 LEFT JOIN incident_left_objects lo ON lo.incident = i.id
                 WHERE i.uuid = ?1",
            )?;
            let found = stmt
                .query_row([id.as_bytes().as_slice()], read_incident_base)
                .optional()?;
            let Some((incident_id, snapshot_id, mut record)) = found else {
                return Ok(None);
            };
            hydrate_incident(tx, incident_id, snapshot_id, &mut record)?;
            Ok(Some(record))
        })
    }

    /// Queries incidents ordered by `(start_us, id)` in the requested direction, returning one
    /// page and the cursor of the next page when more rows follow.
    ///
    /// Reads live runs only unless `query.run` is `Some`. When `query.limit` is `0` (as in
    /// [`IncidentQuery::default`]), uses `500`; values above `500` are clamped to `500`. When
    /// both `start_us` and `end_us` are given with `start_us >= end_us`, returns an empty page.
    /// The returned cursor holds the `(start_us, id)` of the last incident on the returned page
    /// and acts as a strict bound on the next call. The index scan on `start_us` is bounded on
    /// the upper side (`start_us < end_us` when `end_us` is set).
    pub fn incidents(
        &self,
        query: &IncidentQuery,
    ) -> Result<(Vec<IncidentRecord>, Option<Cursor>), StoreError> {
        if let (Some(start), Some(end)) = (query.start_us, query.end_us)
            && start >= end
        {
            return Ok((Vec::new(), None));
        }

        let effective_limit_u32 = if query.limit == 0 {
            MAX_INCIDENT_LIMIT
        } else {
            query.limit.min(MAX_INCIDENT_LIMIT)
        };
        let effective_limit = effective_limit_u32 as usize;
        let fetch_limit = i64::from(effective_limit_u32) + 1;

        let mut sql = SqlBuilder::new(
            "SELECT i.id, i.uuid, i.run, i.camera, i.kind, i.start_us, i.end_us,
                    i.activity_start_us, i.activity_end_us, i.snapshot_uuid,
                    i.motion_peak, i.motion_grid, i.end_reason,
                    s.id, s.at_us, i.detector_ran,
                    lo.x, lo.y, lo.w, lo.h, lo.with_person,
                    i.camera_kind, i.topic
             FROM incidents i
             JOIN runs r ON r.id = i.run
             LEFT JOIN snapshots s ON s.uuid = i.snapshot_uuid
             LEFT JOIN incident_left_objects lo ON lo.incident = i.id
             WHERE ",
        );

        self.with_read_tx(|tx| {
            push_query(tx, &mut sql, query)?;
            if let Some(cursor) = query.cursor {
                if query.ascending {
                    sql.push_str(" AND (i.start_us, i.id) > (?, ?)");
                } else {
                    sql.push_str(" AND (i.start_us, i.id) < (?, ?)");
                }
                sql.push_param(Value::Integer(cursor.start_us));
                sql.push_param(Value::Integer(cursor.id));
            }
            if query.ascending {
                sql.push_str(" ORDER BY i.start_us ASC, i.id ASC LIMIT ?");
            } else {
                sql.push_str(" ORDER BY i.start_us DESC, i.id DESC LIMIT ?");
            }
            // What reached an area isn't known to SQLite: rows are read until enough of them did.
            sql.push_param(Value::Integer(if query.area.is_some() {
                -1
            } else {
                fetch_limit
            }));
            let mut reached = query
                .area
                .as_ref()
                .map(|area| Reached::new(tx, area, &query.classes));
            let mut stmt = tx.prepare(&sql.sql)?;
            let mut rows = stmt.query(params_from_iter(sql.params.iter()))?;
            let mut page: Vec<(i64, Option<i64>, IncidentRecord)> =
                Vec::with_capacity(effective_limit.saturating_add(1));
            while page.len() <= effective_limit
                && let Some(row) = rows.next()?
            {
                let mut found = read_incident_base(row)?;
                if let Some(reached) = &mut reached {
                    found.2.area_us = reached.at(found.0)?;
                    if found.2.area_us.is_none() {
                        continue;
                    }
                }
                page.push(found);
            }

            let has_more = page.len() > effective_limit;
            if has_more {
                page.truncate(effective_limit);
            }

            let next_cursor = if has_more {
                page.last().map(|(id, _, rec)| Cursor {
                    start_us: rec.row.start_us,
                    id: *id,
                })
            } else {
                None
            };

            let mut records = Vec::with_capacity(page.len());
            for (incident_id, snapshot_id, mut record) in page {
                hydrate_incident(tx, incident_id, snapshot_id, &mut record)?;
                records.push(record);
            }

            Ok((records, next_cursor))
        })
    }

    /// Computes per-camera activity buckets over `[query.start_us, query.end_us)` for live runs.
    ///
    /// Returns one `(camera, Vec<Bucket>)` entry per camera in `query.cameras` order, each with
    /// `ceil((end_us - start_us) / resolution_us)` buckets; when `query.cameras` is empty,
    /// returns every camera that has at least one matching incident in sorted camera-name order.
    /// When `query.end_us <= query.start_us` or `query.resolution_us <= 0`, returns zero buckets
    /// per requested camera. When `(end_us - start_us)` is not a multiple of `resolution_us`, the
    /// final bucket ends at `query.end_us`. Returns [`StoreError::InvalidInput`] if the bucket
    /// count exceeds [`MAX_ACTIVITY_BUCKETS`]. The index scan on `start_us` is bounded on the
    /// upper side (`start_us < query.end_us`).
    pub fn activity(
        &self,
        query: &ActivityQuery,
    ) -> Result<Vec<(String, Vec<Bucket>)>, StoreError> {
        if query.end_us <= query.start_us || query.resolution_us <= 0 {
            return Ok(query
                .cameras
                .iter()
                .map(|c| (c.clone(), Vec::new()))
                .collect());
        }

        let q_start = i128::from(query.start_us);
        let q_end = i128::from(query.end_us);
        let res = i128::from(query.resolution_us);
        let span = q_end - q_start;
        let num_buckets_i128 = (span + res - 1) / res;
        if num_buckets_i128 > MAX_ACTIVITY_BUCKETS as i128 {
            return Err(StoreError::InvalidInput("too many activity buckets"));
        }
        let num_buckets = usize::try_from(num_buckets_i128)
            .map_err(|_| StoreError::InvalidInput("too many activity buckets"))?;

        let mut sql = SqlBuilder::new(
            "SELECT i.id, i.camera, i.kind, i.start_us, i.end_us,
                    i.activity_start_us, i.activity_end_us
             FROM incidents i
             JOIN runs r ON r.id = i.run
             WHERE r.kind = 'live'",
        );
        push_incident_filters(
            &mut sql,
            &query.cameras,
            &query.classes,
            &query.zones,
            &query.kinds,
        );
        sql.push_str(
            " AND i.start_us < ?
              AND COALESCE(i.end_us, ?) > ?
              AND i.start_us < COALESCE(i.end_us, ?)",
        );
        sql.push_param(Value::Integer(query.end_us));
        sql.push_param(Value::Integer(query.now_us));
        sql.push_param(Value::Integer(query.start_us));
        sql.push_param(Value::Integer(query.now_us));

        struct CameraAccum {
            buckets: Vec<Bucket>,
            object_intervals: Vec<(i128, i128)>,
            motion_intervals: Vec<(i128, i128)>,
        }

        let mut per_camera: BTreeMap<String, CameraAccum> = BTreeMap::new();
        self.with_read_tx(|tx| {
            push_overlap_floor(tx, &mut sql, &query.kinds, query.start_us)?;
            let mut reached = query
                .area
                .as_ref()
                .map(|area| Reached::new(tx, area, &query.classes));
            let mut class_stmt =
                tx.prepare_cached("SELECT class FROM incident_classes WHERE incident = ?1")?;

            let mut stmt = tx.prepare(&sql.sql)?;
            let mut rows = stmt.query(params_from_iter(sql.params.iter()))?;
            while let Some(row) = rows.next()? {
                let incident_id: i64 = row.get(0)?;
                let camera: String = row.get(1)?;
                let kind: String = row.get(2)?;
                let inc_start: Us = row.get(3)?;
                let inc_end: Option<Us> = row.get(4)?;
                let act_start: Us = row.get(5)?;
                let act_end: Us = row.get(6)?;

                let eff_start = i128::from(inc_start).max(q_start);
                let eff_end = i128::from(inc_end.unwrap_or(query.now_us)).min(q_end);
                if eff_start >= eff_end {
                    continue;
                }
                if let Some(reached) = &mut reached
                    && reached.at(incident_id)?.is_none()
                {
                    continue;
                }

                let classes = IncidentClasses::load(&mut class_stmt, incident_id)?;
                let accum = per_camera.entry(camera).or_insert_with(|| CameraAccum {
                    buckets: vec![Bucket::default(); num_buckets],
                    object_intervals: Vec::new(),
                    motion_intervals: Vec::new(),
                });

                let k0 = usize::try_from((eff_start - q_start) / res).unwrap_or(0);
                let k1 = usize::try_from((eff_end - 1 - q_start) / res)
                    .unwrap_or(num_buckets.saturating_sub(1))
                    .min(num_buckets.saturating_sub(1));
                for bucket in accum
                    .buckets
                    .get_mut(k0..=k1)
                    .into_iter()
                    .flat_map(|s| s.iter_mut())
                {
                    bucket.count = bucket.count.saturating_add(1);
                    classes.count(&mut bucket.by_class, &mut bucket.by_type);
                }

                let clamped_act_start = i128::from(act_start).max(q_start);
                let clamped_act_end = i128::from(act_end).min(q_end);
                if clamped_act_start < clamped_act_end {
                    match kind.as_str() {
                        "object" => accum
                            .object_intervals
                            .push((clamped_act_start, clamped_act_end)),
                        "motion" => accum
                            .motion_intervals
                            .push((clamped_act_start, clamped_act_end)),
                        _ => {}
                    }
                }
            }
            Ok(())
        })?;

        for accum in per_camera.values_mut() {
            let merged_obj = merge_intervals(std::mem::take(&mut accum.object_intervals));
            accumulate_intervals(
                &merged_obj,
                q_start,
                q_end,
                res,
                &mut accum.buckets,
                |bucket, add| bucket.active_us = bucket.active_us.saturating_add(add),
            );

            let merged_mot = merge_intervals(std::mem::take(&mut accum.motion_intervals));
            accumulate_intervals(
                &merged_mot,
                q_start,
                q_end,
                res,
                &mut accum.buckets,
                |bucket, add| bucket.motion_us = bucket.motion_us.saturating_add(add),
            );
        }

        if query.cameras.is_empty() {
            Ok(per_camera
                .into_iter()
                .map(|(cam, accum)| (cam, accum.buckets))
                .collect())
        } else {
            let mut out = Vec::with_capacity(query.cameras.len());
            for cam in &query.cameras {
                let buckets = per_camera
                    .get(cam)
                    .map(|accum| accum.buckets.clone())
                    .unwrap_or_else(|| vec![Bucket::default(); num_buckets]);
                out.push((cam.clone(), buckets));
            }
            Ok(out)
        }
    }

    /// Counts live-run incidents on the local calendar day of their `start_us` in `tz`, for each
    /// date in `from..=to` inclusive.
    ///
    /// Days run from local midnight to the next local midnight in `tz` (using compatible
    /// disambiguation when a transition falls on midnight). Returns an empty vector when
    /// `from > to`. When `kinds` is empty, matches `"object"` and `"motion"`. `area` is as in
    /// [`IncidentQuery::area`]. Returns
    /// [`StoreError::InvalidInput`] if a local midnight in `from..=to` (or the day after `to`)
    /// falls outside `jiff`'s representable timestamp range.
    #[allow(clippy::too_many_arguments)]
    pub fn activity_days(
        &self,
        cameras: &[String],
        classes: &[u16],
        zones: &[String],
        kinds: &[String],
        from: Date,
        to: Date,
        tz: &TimeZone,
        area: Option<&Area>,
    ) -> Result<Vec<DayCounts>, StoreError> {
        if from > to {
            return Ok(Vec::new());
        }

        let mut dates = Vec::new();
        let mut boundaries = Vec::new();
        let mut current = from;
        loop {
            dates.push(current);
            boundaries.push(local_midnight_us(current, tz)?);
            if current == to {
                break;
            }
            current = current
                .tomorrow()
                .map_err(|_| StoreError::InvalidInput("date out of range"))?;
        }
        let end_boundary = match to.tomorrow() {
            Ok(next_day) => local_midnight_us(next_day, tz)?,
            Err(_) => boundaries
                .last()
                .copied()
                .unwrap_or(0)
                .saturating_add(ONE_DAY_US),
        };
        boundaries.push(end_boundary);

        let mut days = Vec::with_capacity(dates.len());
        for (i, date) in dates.into_iter().enumerate() {
            let start_us = boundaries.get(i).copied().unwrap_or(0);
            let end_us = boundaries
                .get(i.saturating_add(1))
                .copied()
                .unwrap_or(start_us);
            days.push(DayCounts {
                date,
                start_us,
                end_us,
                count: 0,
                by_class: BTreeMap::new(),
                by_type: BTreeMap::new(),
                by_camera: BTreeMap::new(),
            });
        }

        let first_start = boundaries.first().copied().unwrap_or(0);
        let last_end = boundaries.last().copied().unwrap_or(first_start);

        let mut sql = SqlBuilder::new(
            "SELECT i.id, i.camera, i.start_us
             FROM incidents i
             JOIN runs r ON r.id = i.run
             WHERE r.kind = 'live'",
        );
        push_incident_filters(&mut sql, cameras, classes, zones, kinds);
        sql.push_str(" AND i.start_us >= ? AND i.start_us < ?");
        sql.push_param(Value::Integer(first_start));
        sql.push_param(Value::Integer(last_end));

        self.with_read_tx(|tx| {
            let mut reached = area.map(|area| Reached::new(tx, area, classes));
            let mut class_stmt =
                tx.prepare_cached("SELECT class FROM incident_classes WHERE incident = ?1")?;

            let mut stmt = tx.prepare(&sql.sql)?;
            let mut rows = stmt.query(params_from_iter(sql.params.iter()))?;
            while let Some(row) = rows.next()? {
                let incident_id: i64 = row.get(0)?;
                let camera: String = row.get(1)?;
                let start_us: Us = row.get(2)?;

                let pos = boundaries.partition_point(|&b| b <= start_us);
                let Some(day_idx) = pos.checked_sub(1) else {
                    continue;
                };
                let Some(day) = days.get_mut(day_idx) else {
                    continue;
                };
                if let Some(reached) = &mut reached
                    && reached.at(incident_id)?.is_none()
                {
                    continue;
                }

                day.count = day.count.saturating_add(1);
                let cam_entry = day.by_camera.entry(camera).or_insert(0);
                *cam_entry = cam_entry.saturating_add(1);

                IncidentClasses::load(&mut class_stmt, incident_id)?
                    .count(&mut day.by_class, &mut day.by_type);
            }
            Ok(())
        })?;

        Ok(days)
    }

    /// Looks up a run by integer ID.
    pub fn run(&self, run: RunId) -> Result<Option<crate::StoredRun>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT id, uuid, kind, model, model_sha256, compute, label, started_us, ended_us, options
                 FROM runs
                 WHERE id = ?1",
            )?;
            stmt.query_row([run.0], |row| {
                Ok(crate::StoredRun {
                    row: crate::store::read_run_row(row)?,
                    options: row.get(9)?,
                })
            })
            .optional()
            .map_err(StoreError::from)
        })
    }

    /// Looks up a run by UUID.
    pub fn run_by_uuid(&self, uuid: Uuid) -> Result<Option<crate::StoredRun>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT id, uuid, kind, model, model_sha256, compute, label, started_us, ended_us, options
                 FROM runs
                 WHERE uuid = ?1",
            )?;
            stmt.query_row([uuid.as_bytes().as_slice()], |row| {
                Ok(crate::StoredRun {
                    row: crate::store::read_run_row(row)?,
                    options: row.get(9)?,
                })
            })
            .optional()
            .map_err(StoreError::from)
        })
    }

    /// Counts `(all, confirmed)` tracks of `run` on `camera` with a sample in `[start_us, end_us)`.
    pub fn run_track_counts(
        &self,
        run: RunId,
        camera: &str,
        start_us: Us,
        end_us: Us,
    ) -> Result<(u64, u64), StoreError> {
        if end_us <= start_us {
            return Ok((0, 0));
        }
        let end_inclusive = end_us.saturating_sub(1);
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT t.id, t.confirmed_us
                 FROM tracks t
                 WHERE t.run = ?1
                   AND t.camera = ?2
                   AND t.last_us >= ?3
                   AND t.start_us <= ?4
                   AND EXISTS (
                       SELECT 1 FROM sample_chunks sc
                       WHERE sc.track = t.id
                         AND sc.end_us >= ?3
                         AND sc.start_us <= ?4
                   )",
            )?;
            let mut chunk_stmt = tx.prepare_cached(
                "SELECT start_us, end_us, count, data
                 FROM sample_chunks
                 WHERE track = ?1
                   AND end_us >= ?2
                   AND start_us <= ?3
                 ORDER BY start_us ASC",
            )?;
            let mut rows = stmt.query(rusqlite::params![run.0, camera, start_us, end_inclusive])?;
            let mut all = 0u64;
            let mut confirmed = 0u64;
            while let Some(row) = rows.next()? {
                let track_id: i64 = row.get(0)?;
                let is_confirmed = row.get::<_, Option<Us>>(1)?.is_some();
                let mut chunks =
                    chunk_stmt.query(rusqlite::params![track_id, start_us, end_inclusive])?;
                let mut has_sample = false;
                while let Some(chunk) = chunks.next()? {
                    let c_start: Us = chunk.get(0)?;
                    let c_end: Us = chunk.get(1)?;
                    if c_start >= start_us || c_end <= end_inclusive {
                        has_sample = true;
                        break;
                    }
                    let count = read_chunk_count(chunk, 2)?;
                    let data: Vec<u8> = chunk.get(3)?;
                    if decode_chunk(c_start, count, &data)?
                        .into_iter()
                        .any(|s| s.at_us >= start_us && s.at_us <= end_inclusive)
                    {
                        has_sample = true;
                        break;
                    }
                }
                if has_sample {
                    all = all.saturating_add(1);
                    if is_confirmed {
                        confirmed = confirmed.saturating_add(1);
                    }
                }
            }
            Ok((all, confirmed))
        })
    }

    /// Distinct camera identifiers recorded in `camera_settings` for `run`, ordered ascending.
    pub fn run_cameras(&self, run: RunId) -> Result<Vec<String>, StoreError> {
        self.with_read_tx(|tx| {
            let mut stmt = tx.prepare_cached(
                "SELECT DISTINCT camera FROM camera_settings WHERE run = ?1 ORDER BY camera ASC",
            )?;
            let mut rows = stmt.query([run.0])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row.get(0)?);
            }
            Ok(out)
        })
    }

    /// When something first reached `area` during the incident `id`, a track of `classes` when there are any
    /// ([`IncidentQuery::area`]); `None` when nothing did or there is no such incident.
    pub fn area_us(
        &self,
        id: Uuid,
        area: &Area,
        classes: &[u16],
    ) -> Result<Option<Us>, StoreError> {
        self.with_read_tx(|tx| match row_of(tx, id)? {
            Some(row) => Reached::new(tx, area, classes).at(row),
            None => Ok(None),
        })
    }

    pub(crate) fn with_read_tx<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }
}

pub(crate) fn load_track_zones(
    conn: &Connection,
    track_id: i64,
) -> Result<Vec<(String, Us)>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT zone, entered_us
         FROM track_zones
         WHERE track = ?1
         ORDER BY zone ASC",
    )?;
    let mut rows = stmt.query([track_id])?;
    let mut zones = Vec::new();
    while let Some(row) = rows.next()? {
        zones.push((row.get(0)?, row.get(1)?));
    }
    Ok(zones)
}

fn hydrate_incident(
    conn: &Connection,
    incident_id: i64,
    snapshot_id: Option<i64>,
    record: &mut IncidentRecord,
) -> Result<(), StoreError> {
    {
        let mut stmt = conn.prepare_cached(
            "SELECT t.uuid
             FROM incident_tracks it
             JOIN tracks t ON t.id = it.track
             WHERE it.incident = ?1
             ORDER BY t.id ASC",
        )?;
        let mut rows = stmt.query([incident_id])?;
        while let Some(row) = rows.next()? {
            record.row.tracks.push(read_uuid(row, 0)?);
        }
    }
    {
        let mut stmt = conn.prepare_cached(
            "SELECT class, parent
             FROM incident_classes
             WHERE incident = ?1
             ORDER BY class ASC",
        )?;
        let mut rows = stmt.query([incident_id])?;
        while let Some(row) = rows.next()? {
            record
                .row
                .classes
                .push((read_u16(row, 0)?, read_u16(row, 1)?));
        }
    }
    {
        let mut stmt = conn.prepare_cached(
            "SELECT zone
             FROM incident_zones
             WHERE incident = ?1
             ORDER BY zone ASC",
        )?;
        let mut rows = stmt.query([incident_id])?;
        while let Some(row) = rows.next()? {
            record.row.zones.push(row.get(0)?);
        }
    }
    if let Some(snap_id) = snapshot_id {
        (record.snapshot_widths, record.snapshot_subject) = snapshot_pictures(conn, snap_id)?;
    }
    record.found_later = crate::later::found_later(conn, incident_id)?;
    let related_kinds: [&str; 2] = match record.row.kind.as_str() {
        "camera" => OWN_KINDS,
        "object" | "motion" => ["camera"; 2],
        _ => return Ok(()),
    };
    let floor = overlap_floor(conn, related_kinds, record.row.start_us)?;
    let mut stmt = conn.prepare_cached(RELATED_SQL)?;
    let mut rows = stmt.query(rusqlite::params![
        &record.row.camera,
        related_kinds[0],
        related_kinds[1],
        floor,
        record.row.end_us.unwrap_or(Us::MAX),
        record.row.start_us,
    ])?;
    while let Some(row) = rows.next()? {
        record.related.push(read_uuid(row, 0)?);
    }
    Ok(())
}

/// The earliest start an incident of `kinds` that is open or ends after `at_us` can have: none that started before it is
/// long enough. [`Us::MAX`] when there are none of `kinds`. A search for the incidents that overlap a time starts here,
/// not at the oldest one kept.
fn overlap_floor<'a>(
    conn: &Connection,
    kinds: impl IntoIterator<Item = &'a str>,
    at_us: Us,
) -> Result<Us, StoreError> {
    let mut stmt = conn.prepare_cached(OVERLAP_FLOOR_SQL)?;
    let mut floor = Us::MAX;
    for kind in kinds {
        let (longest, open): (Option<Us>, Option<Us>) =
            stmt.query_row([kind], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let closed = longest.map(|longest| at_us.saturating_sub(longest));
        floor = closed.into_iter().chain(open).fold(floor, Us::min);
    }
    Ok(floor)
}

/// A stored snapshot's widths, ascending, and its subject crop.
fn snapshot_pictures(
    conn: &Connection,
    snapshot_id: i64,
) -> Result<(Vec<u16>, Option<StoredSubject>), StoreError> {
    let mut widths = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT width
         FROM snapshot_images
         WHERE snapshot = ?1
         ORDER BY width ASC",
    )?;
    let mut rows = stmt.query([snapshot_id])?;
    while let Some(row) = rows.next()? {
        widths.push(read_u16(row, 0)?);
    }
    let subject = conn
        .prepare_cached(
            "SELECT x, y, w, h, width, height
             FROM snapshot_subjects
             WHERE snapshot = ?1",
        )?
        .query_row([snapshot_id], |row| {
            let f = |i: usize| row.get::<_, f64>(i).map(|v| v as f32);
            Ok(StoredSubject {
                region: Rect {
                    x: f(0)?,
                    y: f(1)?,
                    w: f(2)?,
                    h: f(3)?,
                },
                width: read_u16(row, 4)?,
                height: read_u16(row, 5)?,
            })
        })
        .optional()?;
    Ok((widths, subject))
}

struct SqlBuilder {
    sql: String,
    params: Vec<Value>,
}

impl SqlBuilder {
    fn new(initial: &str) -> Self {
        Self {
            sql: initial.to_owned(),
            params: Vec::new(),
        }
    }

    fn push_str(&mut self, part: &str) {
        self.sql.push_str(part);
    }

    fn push_param(&mut self, value: Value) {
        self.params.push(value);
    }

    fn push_in_strings(&mut self, items: &[String]) {
        self.sql.push('(');
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(", ");
            }
            self.sql.push('?');
            self.params.push(Value::Text(item.clone()));
        }
        self.sql.push(')');
    }

    fn push_in_ints(&mut self, items: &[i64]) {
        self.sql.push('(');
        for (i, &item) in items.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(", ");
            }
            self.sql.push('?');
            self.params.push(Value::Integer(item));
        }
        self.sql.push(')');
    }
}

/// The rows of every incident `query` matches, in no order; its limit, cursor and order are not looked at.
pub(crate) fn matching_incidents(
    conn: &Connection,
    query: &IncidentQuery,
) -> Result<Vec<i64>, StoreError> {
    if let (Some(start), Some(end)) = (query.start_us, query.end_us)
        && start >= end
    {
        return Ok(Vec::new());
    }
    let mut sql =
        SqlBuilder::new("SELECT i.id FROM incidents i JOIN runs r ON r.id = i.run WHERE ");
    push_query(conn, &mut sql, query)?;
    let mut stmt = conn.prepare(&sql.sql)?;
    let rows = stmt.query_map(params_from_iter(sql.params.iter()), |r| r.get(0))?;
    let mut found: Vec<i64> = rows.collect::<Result<_, _>>()?;
    if let Some(area) = &query.area {
        let mut reached = Reached::new(conn, area, &query.classes);
        let mut there = Vec::new();
        for id in found {
            if reached.at(id)?.is_some() {
                there.push(id);
            }
        }
        found = there;
    }
    Ok(found)
}

/// The conditions of `query` on incidents `i` and their runs `r`, all but its cursor.
fn push_query(
    conn: &Connection,
    sql: &mut SqlBuilder,
    query: &IncidentQuery,
) -> Result<(), StoreError> {
    match query.run {
        Some(run_id) => {
            sql.push_str("i.run = ?");
            sql.push_param(Value::Integer(run_id.0));
        }
        None => {
            sql.push_str("r.kind = 'live'");
        }
    }

    push_incident_filters(
        sql,
        &query.cameras,
        &query.classes,
        &query.zones,
        &query.kinds,
    );

    if let Some(start) = query.start_us {
        sql.push_str(" AND (i.end_us IS NULL OR i.end_us > ?)");
        sql.push_param(Value::Integer(start));
        push_overlap_floor(conn, sql, &query.kinds, start)?;
    }
    if let Some(end) = query.end_us {
        sql.push_str(" AND i.start_us < ?");
        sql.push_param(Value::Integer(end));
    }
    Ok(())
}

/// Leaves out the incidents that started too early to be going on at `at_us` ([`overlap_floor`]).
fn push_overlap_floor(
    conn: &Connection,
    sql: &mut SqlBuilder,
    kinds: &[String],
    at_us: Us,
) -> Result<(), StoreError> {
    let floor = if kinds.is_empty() {
        overlap_floor(conn, OWN_KINDS, at_us)?
    } else {
        overlap_floor(conn, kinds.iter().map(String::as_str), at_us)?
    };
    sql.push_str(" AND i.start_us >= ?");
    sql.push_param(Value::Integer(floor));
    Ok(())
}

fn push_incident_filters(
    sql: &mut SqlBuilder,
    cameras: &[String],
    classes: &[u16],
    zones: &[String],
    kinds: &[String],
) {
    if !cameras.is_empty() {
        // Several cameras are read by time (the `+` keeps SQLite off the index on the camera): by camera, every
        // incident they have would be read and sorted to answer one page.
        let many = cameras.len() > 1;
        sql.push_str(if many {
            " AND +i.camera IN "
        } else {
            " AND i.camera IN "
        });
        sql.push_in_strings(cameras);
    }

    if kinds.is_empty() {
        sql.push_str(" AND i.kind IN ('object', 'motion')");
    } else {
        sql.push_str(" AND i.kind IN ");
        sql.push_in_strings(kinds);
    }

    if !classes.is_empty() {
        let mut parents = BTreeSet::new();
        let mut all = BTreeSet::new();
        for &code in classes {
            all.insert(i64::from(code));
            if code < 100 {
                parents.insert(i64::from(code));
            }
        }
        // Classes that count under a listed one without being kinds of it: riders under vehicles.
        for entry in sw_geom::builtin_classes() {
            if sw_geom::list_covers_class(classes, entry.code)
                && !classes.contains(&sw_geom::parent(entry.code))
            {
                all.insert(i64::from(entry.code));
            }
        }
        let all_vec: Vec<i64> = all.into_iter().collect();
        let parents_vec: Vec<i64> = parents.into_iter().collect();

        sql.push_str(
            " AND EXISTS (SELECT 1 FROM incident_classes ic WHERE ic.incident = i.id AND ",
        );
        if parents_vec.is_empty() {
            sql.push_str("ic.class IN ");
            sql.push_in_ints(&all_vec);
        } else {
            sql.push_str("(ic.parent IN ");
            sql.push_in_ints(&parents_vec);
            sql.push_str(" OR ic.class IN ");
            sql.push_in_ints(&all_vec);
            sql.push_str(")");
        }
        sql.push_str(")");
    }

    if !zones.is_empty() {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM incident_zones iz WHERE iz.incident = i.id AND iz.zone IN ",
        );
        sql.push_in_strings(zones);
        sql.push_str(")");
    }
}

/// What one incident counts under: each class it holds, and each top-level class those count under, once.
struct IncidentClasses {
    types: BTreeSet<u16>,
    tops: BTreeSet<u16>,
}

impl IncidentClasses {
    /// Reads them with `stmt`, which selects the `class` column of an incident's `incident_classes` rows.
    fn load(
        stmt: &mut rusqlite::CachedStatement<'_>,
        incident_id: i64,
    ) -> Result<Self, StoreError> {
        let mut types = BTreeSet::new();
        let mut rows = stmt.query([incident_id])?;
        while let Some(row) = rows.next()? {
            types.insert(read_u16(row, 0)?);
        }
        let tops = types
            .iter()
            .flat_map(|&class| sw_geom::counted_under(class))
            .collect();
        Ok(Self { types, tops })
    }

    /// Adds one incident to the counts per top-level class and per class.
    fn count(&self, by_class: &mut BTreeMap<u16, u32>, by_type: &mut BTreeMap<u16, u32>) {
        for (codes, counts) in [(&self.tops, by_class), (&self.types, by_type)] {
            for &code in codes {
                let entry = counts.entry(code).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }
    }
}

fn merge_intervals(mut intervals: Vec<(i128, i128)>) -> Vec<(i128, i128)> {
    intervals.retain(|&(s, e)| s < e);
    intervals.sort_unstable();
    let mut merged: Vec<(i128, i128)> = Vec::with_capacity(intervals.len());
    for (s, e) in intervals {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            if e > last.1 {
                last.1 = e;
            }
        } else {
            merged.push((s, e));
        }
    }
    merged
}

fn accumulate_intervals(
    intervals: &[(i128, i128)],
    q_start: i128,
    q_end: i128,
    res: i128,
    buckets: &mut [Bucket],
    mut add_fn: impl FnMut(&mut Bucket, u64),
) {
    let last_bucket_idx = buckets.len().saturating_sub(1);
    for &(s, e) in intervals {
        if s >= e {
            continue;
        }
        let k0 = usize::try_from((s - q_start) / res).unwrap_or(0);
        let k1 = usize::try_from((e - 1 - q_start) / res)
            .unwrap_or(last_bucket_idx)
            .min(last_bucket_idx);
        for k in k0..=k1 {
            let b_start = q_start + i128::try_from(k).unwrap_or(0) * res;
            let b_end = (b_start + res).min(q_end);
            let overlap = e.min(b_end) - s.max(b_start);
            if overlap > 0
                && let Ok(overlap_u64) = u64::try_from(overlap)
                && let Some(bucket) = buckets.get_mut(k)
            {
                add_fn(bucket, overlap_u64);
            }
        }
    }
}

fn local_midnight_us(date: Date, tz: &TimeZone) -> Result<Us, StoreError> {
    let zoned = tz
        .to_ambiguous_zoned_datetime(date.at(0, 0, 0, 0))
        .compatible()
        .map_err(|_| StoreError::InvalidInput("local midnight out of range"))?;
    Ok(zoned.timestamp().as_microsecond())
}

fn push_b64(out: &mut String, sextet: u8) {
    if let Some(&ch) = BASE64URL_ALPHABET.get(usize::from(sextet)) {
        out.push(char::from(ch));
    }
}

fn decode_b64_byte(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub(crate) fn read_track_base(row: &Row<'_>) -> rusqlite::Result<(i64, TrackRecord)> {
    let id: i64 = row.get(0)?;
    let record = TrackRecord {
        row: TrackRow {
            uuid: read_uuid(row, 1)?,
            run: RunId(row.get(2)?),
            camera: row.get(3)?,
            class: read_u16(row, 4)?,
            start_us: row.get(5)?,
            last_us: row.get(6)?,
            end_us: row.get(7)?,
            end_reason: row.get(8)?,
            confirmed_us: row.get(9)?,
            moved_us: row.get(10)?,
            counted_us: row.get(16)?,
            stationary_since_us: row.get(11)?,
            max_confidence: read_u16(row, 12)?,
            samples: read_u32(row, 13)?,
        },
        run_uuid: read_uuid(row, 14)?,
        zones: Vec::new(),
        model: row.get(15)?,
    };
    Ok((id, record))
}

fn read_incident_base(row: &Row<'_>) -> rusqlite::Result<(i64, Option<i64>, IncidentRecord)> {
    let id: i64 = row.get(0)?;
    let motion_peak: Option<f64> = row.get(10)?;
    let snapshot_id: Option<i64> = row.get(13)?;
    let snapshot_at_us: Option<Us> = row.get(14)?;
    let region = match (
        row.get::<_, Option<f64>>(16)?,
        row.get::<_, Option<f64>>(17)?,
        row.get::<_, Option<f64>>(18)?,
        row.get::<_, Option<f64>>(19)?,
    ) {
        (Some(x), Some(y), Some(w), Some(h)) => {
            Rect::new(x as f32, y as f32, w as f32, h as f32).ok()
        }
        _ => None,
    };
    let with_person: Option<bool> = row.get(20)?;
    let record = IncidentRecord {
        row: IncidentRow {
            uuid: read_uuid(row, 1)?,
            run: RunId(row.get(2)?),
            camera: row.get(3)?,
            kind: row.get(4)?,
            start_us: row.get(5)?,
            end_us: row.get(6)?,
            activity_start_us: row.get(7)?,
            activity_end_us: row.get(8)?,
            snapshot: read_opt_uuid(row, 9)?,
            motion_peak: motion_peak.map(|v| v as f32),
            motion_grid: row.get(11)?,
            detector_ran: row.get(15)?,
            camera_kind: row.get(21)?,
            topic: row.get(22)?,
            end_reason: row.get(12)?,
            tracks: Vec::new(),
            classes: Vec::new(),
            zones: Vec::new(),
            region,
            with_person,
        },
        snapshot_at_us,
        snapshot_widths: Vec::new(),
        snapshot_subject: None,
        related: Vec::new(),
        found_later: None,
        area_us: None,
    };
    Ok((id, snapshot_id, record))
}

pub(crate) fn read_chunk_count(row: &Row<'_>, idx: usize) -> rusqlite::Result<usize> {
    let val: i64 = row.get(idx)?;
    usize::try_from(val)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Integer, Box::new(e)))
}

fn read_uuid(row: &Row<'_>, idx: usize) -> rusqlite::Result<Uuid> {
    let bytes: Vec<u8> = row.get(idx)?;
    Uuid::from_slice(&bytes)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Blob, Box::new(e)))
}

fn read_opt_uuid(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<Uuid>> {
    let bytes: Option<Vec<u8>> = row.get(idx)?;
    bytes
        .map(|b| {
            Uuid::from_slice(&b).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(idx, Type::Blob, Box::new(e))
            })
        })
        .transpose()
}

fn read_u16(row: &Row<'_>, idx: usize) -> rusqlite::Result<u16> {
    let val: i64 = row.get(idx)?;
    u16::try_from(val)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Integer, Box::new(e)))
}

fn read_u32(row: &Row<'_>, idx: usize) -> rusqlite::Result<u32> {
    let val: i64 = row.get(idx)?;
    u32::try_from(val)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(idx, Type::Integer, Box::new(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_edge_cases() {
        for cursor in [
            Cursor { start_us: 0, id: 0 },
            Cursor {
                start_us: i64::MIN,
                id: i64::MAX,
            },
            Cursor {
                start_us: i64::MAX,
                id: i64::MIN,
            },
            Cursor {
                start_us: -1,
                id: -1,
            },
        ] {
            let encoded = cursor.encode();
            assert_eq!(encoded.len(), 22);
            assert!(
                encoded
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            );
            assert_eq!(Cursor::decode(&encoded), Some(cursor));
            assert_eq!(Cursor::decode(&format!("{encoded}==")), Some(cursor));
        }

        // Wrong lengths, invalid characters, non-canonical trailing bits.
        assert_eq!(Cursor::decode(""), None);
        assert_eq!(Cursor::decode("x"), None);
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAAA"), None);
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAAAAA"), None);
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAAAA="), None);
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAAAA+A"), None);
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAA+A"), None);
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAA/A"), None);
        // Low 4 bits of 22nd sextet non-zero ('B' = 1).
        assert_eq!(Cursor::decode("AAAAAAAAAAAAAAAAAAAAAB"), None);
    }

    #[test]
    fn merge_intervals_handles_overlap_touching_and_empty() {
        let merged = merge_intervals(vec![(20, 50), (0, 40), (60, 60), (50, 55), (100, 90)]);
        assert_eq!(merged, vec![(0, 55)]);
    }

    #[test]
    fn camera_samples_uses_its_indexes() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::AnalysisStore::open(
            &dir.path().join("analysis.sqlite"),
            &dir.path().join("analysis"),
        )
        .unwrap();
        let reader = store.reader().unwrap();
        let explain = |sql: &str, first: rusqlite::types::Value| -> Vec<String> {
            let mut stmt = reader
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            stmt.query_map(rusqlite::params![first, 0i64, 1i64], |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
        };
        let tracks = explain(CAMERA_SAMPLES_TRACKS_SQL, "cam".to_owned().into());
        assert!(
            tracks
                .iter()
                .any(|l| l.contains("USING INDEX tracks_camera_last (camera=? AND last_us>?)")),
            "unexpected tracks plan: {tracks:?}"
        );
        let chunks = explain(CAMERA_SAMPLES_CHUNKS_SQL, 1i64.into());
        assert!(
            chunks.iter().any(|l| l.starts_with("SEARCH ")
                && (l.contains("PRIMARY KEY") || l.contains("sqlite_autoindex_sample_chunks"))),
            "unexpected chunks plan: {chunks:?}"
        );
        for line in tracks.iter().chain(&chunks) {
            assert!(
                !line.contains("USE TEMP B-TREE"),
                "a temp B-tree: {tracks:?} {chunks:?}"
            );
            assert!(!line.starts_with("SCAN "), "a scan: {tracks:?} {chunks:?}");
        }
    }

    #[test]
    fn active_tracks_before_uses_its_indexes() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("analysis.sqlite");
        let img = dir.path().join("analysis");
        let store = crate::AnalysisStore::open(&db, &img).unwrap();
        let reader = store.reader().unwrap();

        let explain = |sql: &str| -> Vec<String> {
            let mut stmt = reader
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            stmt.query_map(rusqlite::params!["cam", 0i64], |r| r.get::<_, String>(3))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };

        let ended_plan = explain(ACTIVE_TRACKS_ENDED_SQL);
        assert!(
            ended_plan.iter().any(
                |line| line.contains("USING INDEX tracks_camera_last (camera=? AND last_us>?)")
            ),
            "unexpected ended-tracks plan: {ended_plan:?}"
        );
        for line in &ended_plan {
            assert!(
                !line.contains("USE TEMP B-TREE"),
                "ended-tracks plan uses temp B-tree: {ended_plan:?}"
            );
            assert!(
                !line.starts_with("SCAN "),
                "ended-tracks plan scans instead of searching index: {ended_plan:?}"
            );
        }

        let open_plan = explain(ACTIVE_TRACKS_OPEN_SQL);
        assert!(
            open_plan
                .iter()
                .any(|line| line.contains("USING INDEX tracks_open")),
            "unexpected open-tracks plan: {open_plan:?}"
        );
        for line in &open_plan {
            assert!(
                !line.contains("USE TEMP B-TREE"),
                "open-tracks plan uses temp B-tree: {open_plan:?}"
            );
            assert!(
                !line.starts_with("SCAN ") || line.contains("USING INDEX tracks_open"),
                "open-tracks plan scans table instead of partial index: {open_plan:?}"
            );
        }
    }
}
