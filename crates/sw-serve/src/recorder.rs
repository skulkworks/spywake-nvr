//! Read-only recorder handles. Publishing a new topology never waits for a client or a disk read.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, RwLock},
};
use sw_api::{Id, Status};
use sw_control::{Error, Result};
use sw_ingest::PacketBus;
use sw_store::ArchiveReader;

struct State {
    live: BTreeMap<String, PacketBus>,
    /// Each running stream's sound, by the same names.
    sounds: BTreeMap<String, sw_ingest::SoundBus>,
    /// How each running stream does, by the same names.
    monitors: BTreeMap<String, Arc<sw_ingest::Monitor>>,
    /// Each recording camera's login gate, by archive name, which an add to the same device shares.
    /// Each configured camera's login gate with the login fingerprint it was made for, by archive name.
    gates: BTreeMap<String, (String, Arc<sw_ingest::CameraAuth>)>,
    archives: Vec<ArchiveReader>,
    /// The open footage locations by ID, for the removal count and progress.
    locations: Vec<crate::removal::OpenLocation>,
    /// Locations no longer open whose archive has yet to finish its shutdown on a drive that does not answer.
    retiring: BTreeSet<Id>,
    status: Option<Arc<Status>>,
    /// Configured footage segment length, for estimating what a recorded binding holds.
    segment_us: u64,
}
impl Default for State {
    fn default() -> Self {
        Self {
            live: Default::default(),
            sounds: BTreeMap::new(),
            monitors: BTreeMap::new(),
            gates: Default::default(),
            archives: Default::default(),
            locations: Default::default(),
            retiring: Default::default(),
            status: None,
            segment_us: 60_000_000,
        }
    }
}

/// Shared handle for publishing the active stream directory and recorder measurements.
#[derive(Clone)]
pub struct Recorder(Arc<RwLock<State>>, Arc<Signals>);
/// Two wake signals, so a socket wakes only for what concerns it.
struct Signals {
    /// A committed control write that may change a credential, a grant or a camera: every socket rechecks.
    access: tokio::sync::watch::Sender<u64>,
    /// A commit that added journal entries: event sockets read on if the journal head moved past what they scanned.
    journal: tokio::sync::watch::Sender<u64>,
    /// The recorder's configuration polls finished so far; 0 while no recorder polls (a server without one).
    polls: tokio::sync::watch::Sender<u64>,
    /// How many are watching from away from home.
    away: std::sync::atomic::AtomicUsize,
}

/// Counts somebody watching from away until it is dropped.
pub struct Away(Arc<Signals>);
impl Drop for Away {
    fn drop(&mut self) {
        self.0
            .away
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}
impl Default for Recorder {
    fn default() -> Self {
        Self(
            Default::default(),
            Arc::new(Signals {
                access: tokio::sync::watch::channel(0).0,
                journal: tokio::sync::watch::channel(0).0,
                polls: tokio::sync::watch::channel(0).0,
                away: Default::default(),
            }),
        )
    }
}
impl Recorder {
    /// Whether anybody watches from away from home: their pictures and the backup's uploads share the line.
    pub fn watched_from_away(&self) -> bool {
        self.1.away.load(std::sync::atomic::Ordering::Relaxed) > 0
    }
    /// Counts somebody watching from away.
    pub fn watching_from_away(&self) -> Away {
        self.1
            .away
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Away(self.1.clone())
    }
    /// Wake every open event, media and export socket after a committed control change that may change authorization
    /// or a camera, including one made on another control connection.
    pub fn changed(&self) {
        self.1.access.send_modify(|n| *n = n.wrapping_add(1));
        self.1.journal.send_modify(|n| *n = n.wrapping_add(1));
    }
    /// The recorder finished a configuration poll: it read the configuration and applied it, closing the archive of
    /// every location no longer configured and publishing the open locations ([`Recorder::publish_locations`]).
    pub fn polled(&self) {
        self.1.polls.send_modify(|n| *n = n.wrapping_add(1));
    }
    /// After a committed storage deletion: waits, at most `bound`, until a configuration poll that started after the
    /// call has finished and no location of `ids` is open or retiring, so its archive has been shut down, every
    /// writer joined and its maintenance and pruning ended, and nothing of it is written or pruned any more.
    /// `true` at once when no recorder polls.
    pub(crate) async fn closed(&self, ids: &[Id], bound: std::time::Duration) -> bool {
        let mut polls = self.1.polls.subscribe();
        let start = *polls.borrow_and_update();
        if start == 0 {
            return true;
        }
        let open = || {
            self.0.read().map_or(true, |s| {
                ids.iter()
                    .any(|id| s.locations.iter().any(|l| l.id == *id) || s.retiring.contains(id))
            })
        };
        tokio::time::timeout(bound, async {
            // A poll running now may have read the configuration before the commit: two more finish after one that
            // started later.
            while polls.borrow().wrapping_sub(start) < 2 || open() {
                if polls.changed().await.is_err() {
                    return false;
                }
            }
            true
        })
        .await
        .unwrap_or(false)
    }
    /// Wake only the event sockets after a commit that adds journal entries no credential, grant or camera depends
    /// on, such as camera health.
    pub fn journal_grew(&self) {
        self.1.journal.send_modify(|n| *n = n.wrapping_add(1));
    }
    pub(crate) fn access(&self) -> tokio::sync::watch::Receiver<u64> {
        self.1.access.subscribe()
    }
    pub(crate) fn journal(&self) -> tokio::sync::watch::Receiver<u64> {
        self.1.journal.subscribe()
    }
    /// Replace all read handles after applying a topology change. The maps contain shared handles only.
    pub fn publish(&self, live: BTreeMap<String, PacketBus>, archives: Vec<ArchiveReader>) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        state.live = live;
        state.archives = archives;
    }
    /// Replace the running streams' sound, with their pictures of [`Recorder::publish`].
    pub fn publish_sounds(&self, sounds: BTreeMap<String, sw_ingest::SoundBus>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).sounds = sounds;
    }
    /// Replace the running streams' measurements, with their pictures of [`Recorder::publish`].
    pub fn publish_monitors(&self, monitors: BTreeMap<String, Arc<sw_ingest::Monitor>>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).monitors = monitors;
    }
    /// The measurements of a camera's running streams, by its archive name.
    pub(crate) fn monitors(&self, archive_name: &str) -> Vec<Arc<sw_ingest::Monitor>> {
        let state = self.0.read().unwrap_or_else(|e| e.into_inner());
        [sw_media::StreamKind::Main, sw_media::StreamKind::Sub]
            .into_iter()
            .filter_map(|kind| sw_media::StreamKey::new(archive_name, kind).ok())
            .filter_map(|key| state.monitors.get(&key.to_string()).cloned())
            .collect()
    }
    /// Replace the open footage locations by ID, with the read handles of [`Recorder::publish`].
    pub fn publish_locations(&self, locations: Vec<crate::removal::OpenLocation>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).locations = locations;
    }
    /// Replace the locations whose archive is still retiring: no longer open, its shutdown not yet finished.
    pub fn publish_retiring(&self, retiring: BTreeSet<Id>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).retiring = retiring;
    }
    /// The locations no longer open whose archive is still retiring.
    pub(crate) fn retiring(&self) -> Result<BTreeSet<Id>> {
        Ok(self
            .0
            .read()
            .map_err(|_| Error::Unavailable)?
            .retiring
            .clone())
    }
    /// The open footage locations by ID.
    pub fn locations(&self) -> Result<Vec<crate::removal::OpenLocation>> {
        Ok(self
            .0
            .read()
            .map_err(|_| Error::Unavailable)?
            .locations
            .clone())
    }
    /// Replace the login gates of every configured camera, by archive name, each with the login fingerprint it was
    /// made for, whether the recorder is running the camera or not.
    pub fn publish_gates(&self, gates: BTreeMap<String, (String, Arc<sw_ingest::CameraAuth>)>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).gates = gates;
    }
    /// The login gate for this configured camera's current login (`login`, its fingerprint): the one the recorder's
    /// own handshakes use when it records it. A gate published for another login of the camera is not handed out.
    pub(crate) fn gate(
        &self,
        archive_name: &str,
        login: &str,
    ) -> Option<Arc<sw_ingest::CameraAuth>> {
        let state = self.0.read().ok()?;
        let (fingerprint, gate) = state.gates.get(archive_name)?;
        (fingerprint == login).then(|| gate.clone())
    }
    /// The login gate for a configured camera's current login, waiting a little for the recorder to publish it when
    /// the camera was configured or edited a moment ago. `None` means no login may be sent: the recorder has no gate
    /// for that login.
    pub(crate) async fn configured_gate(
        &self,
        archive_name: &str,
        login: &str,
    ) -> Option<Arc<sw_ingest::CameraAuth>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(gate) = self.gate(archive_name, login) {
                return Some(gate);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    /// Publish the configured segment length in seconds.
    pub fn segment_seconds(&self, seconds: i64) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).segment_us =
            u64::try_from(seconds).unwrap_or(1).max(1) * 1_000_000;
    }
    pub(crate) fn segment_us(&self) -> u64 {
        self.0.read().map(|s| s.segment_us).unwrap_or(1_000_000)
    }
    /// Publish a fully sampled coherent status report.
    pub fn measured(&self, status: Status) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).status = Some(Arc::new(status));
    }
    /// Publish a storage worker failure during the service's exit grace period: the recorder and storage `failed`,
    /// and the failing location's row not mounted, with `fault`. A location opened since the
    /// last sample has no row yet, so it gets a minimal one like the rows of drives that can't be read: every figure
    /// null.
    pub fn failed(&self, location: &Id, fault: sw_api::StorageFault) {
        let mut state = self.0.write().unwrap_or_else(|e| e.into_inner());
        if let Some(status) = state.status.as_mut() {
            let status = Arc::make_mut(status);
            for name in ["recorder", "storage"] {
                status.components.insert(name.into(), "failed".into());
            }
            match status.storage.iter_mut().find(|row| &row.id == location) {
                Some(row) => {
                    row.mounted = false;
                    row.fault = Some(fault);
                }
                None => status.storage.push(sw_api::Space {
                    id: location.clone(),
                    mounted: false,
                    used_bytes: None,
                    free_bytes: None,
                    footage_bytes: None,
                    write_bytes_per_second: None,
                    estimated_days: None,
                    volume_id: None,
                    footage_partial: true,
                    written_24h_bytes: None,
                    images_bytes: None,
                    fault: Some(fault),
                }),
            }
        }
    }
    pub(crate) fn status(&self) -> Result<Status> {
        self.0
            .read()
            .map_err(|_| Error::Unavailable)?
            .status
            .as_deref()
            .cloned()
            .ok_or(Error::Unavailable)
    }
    pub(crate) fn live(&self, name: &str) -> Result<Option<PacketBus>> {
        Ok(self
            .0
            .read()
            .map_err(|_| Error::Unavailable)?
            .live
            .get(name)
            .cloned())
    }
    /// A running stream's sound, whether or not it is taken.
    pub(crate) fn sound(&self, name: &str) -> Result<Option<sw_ingest::SoundBus>> {
        Ok(self
            .0
            .read()
            .map_err(|_| Error::Unavailable)?
            .sounds
            .get(name)
            .cloned())
    }
    pub(crate) fn archives(&self) -> Result<Vec<ArchiveReader>> {
        Ok(self
            .0
            .read()
            .map_err(|_| Error::Unavailable)?
            .archives
            .clone())
    }
    /// Open archive readers, skipping any location the server already knows is away or unreadable.
    /// Uses only what each location's prober and the published status already know; never touches a drive.
    pub fn readable_archives(&self) -> Result<Vec<ArchiveReader>> {
        {
            let state = self.0.read().map_err(|_| Error::Unavailable)?;
            if state.locations.is_empty() {
                return Ok(state.archives.clone());
            }
        }
        let readable = self.readable_locations()?;
        Ok(readable.into_iter().map(|loc| loc.reader).collect())
    }
    /// The open footage locations, skipping the same ones. A configured location that couldn't be opened isn't among them.
    pub fn readable_locations(&self) -> Result<Vec<crate::removal::OpenLocation>> {
        let state = self.0.read().map_err(|_| Error::Unavailable)?;
        let status = state.status.as_deref();
        Ok(state
            .locations
            .iter()
            .filter(|loc| {
                if loc
                    .status
                    .as_ref()
                    .is_some_and(sw_store::StatusReader::known_unavailable)
                {
                    return false;
                }
                if let Some(row) = status.and_then(|s| s.storage.iter().find(|r| r.id == loc.id))
                    && (row.fault.is_some() || (loc.status.is_none() && !row.mounted))
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect())
    }
}

/// One coverage page from `at`: at most `limit` merged intervals, reading at most `limit` intervals per location from the index.
/// Returns the intervals and where the next page starts, if anything may remain.
pub(crate) fn coverage_page(
    readers: &[ArchiveReader],
    key: &sw_media::StreamKey,
    at: i64,
    end: i64,
    limit: usize,
) -> Result<(Vec<sw_api::Range>, Option<i64>)> {
    let mut intervals = vec![];
    // A location that stopped early has read only up to its resume point; nothing past the earliest one is known yet.
    let mut known = end;
    let mut read = 0;
    // A location that cannot be read is logged and skipped; the others still answer.
    for reader in readers {
        let page = match reader.coverage_page(key, at, end, limit, None) {
            Ok(page) => page,
            Err(error) => {
                eprintln!("coverage skips a storage location that cannot be read: {error}");
                continue;
            }
        };
        read += 1;
        intervals.extend(page.intervals);
        if let Some(resume) = page.resume_us {
            known = known.min(resume);
        }
    }
    if read == 0 && !readers.is_empty() {
        return Err(Error::Unavailable);
    }
    intervals.sort_unstable();
    let mut ranges: Vec<(i64, i64)> = vec![];
    for (a, b) in intervals {
        if a >= known {
            break;
        }
        let b = b.min(known);
        if let Some(previous) = ranges.last_mut()
            && previous.1 > a
        {
            previous.1 = previous.1.max(b);
        } else {
            ranges.push((a, b));
        }
    }
    let mut next = (known < end).then_some(known);
    if ranges.len() > limit {
        next = Some(ranges[limit].0);
        ranges.truncate(limit);
    }
    let ranges = ranges
        .into_iter()
        .map(|(a, b)| {
            Ok(sw_api::Range {
                start_us: a.try_into()?,
                end_us: b.try_into()?,
            })
        })
        .collect::<Result<_>>()?;
    Ok((ranges, next))
}

/// A parsed GET /coverage query. Stream names other than main and sub, and repeats, are kept for the value check.
pub(crate) struct SummaryRequest {
    cameras: Vec<Id>,
    streams: Vec<Option<sw_api::Profile>>,
    start: i64,
    end: i64,
    resolution: u64,
}
impl SummaryRequest {
    /// None when the query cannot be read at all: a camera ID that is not an ID, or a missing or malformed number.
    pub(crate) fn parse(q: sw_api::CoverageSummaryQuery) -> Option<Self> {
        let cameras = q
            .cameras
            .split(',')
            .map(|c| Id::try_from(c.to_owned()).ok())
            .collect::<Option<Vec<_>>>()?;
        let streams = q
            .streams
            .as_deref()
            .unwrap_or("main,sub")
            .split(',')
            .map(|s| match s {
                "main" => Some(sw_api::Profile::Main),
                "sub" => Some(sw_api::Profile::Sub),
                _ => None,
            })
            .collect();
        Some(Self {
            cameras,
            streams,
            start: q.start_us.into(),
            end: q.end_us.into(),
            resolution: q.resolution_us.into(),
        })
    }
}

/// Runs of one stream from several locations, clipped to `[start, end)`, with neighbours joined across any gap shorter
/// than `resolution`. A part cut by the interval counts its recorded time in proportion. Parts are added in start
/// order and joined as they come, so it holds only the runs it will return.
struct Summary {
    start: i64,
    end: i64,
    resolution: i64,
    runs: Vec<(i64, i64, i64)>,
}
impl Summary {
    fn new(start: i64, end: i64, resolution: i64) -> Self {
        Self {
            start,
            end,
            resolution,
            runs: vec![],
        }
    }
    fn add(&mut self, r: sw_store::Run) {
        let (a, b) = (r.start.max(self.start), r.end.min(self.end));
        if a >= b {
            return;
        }
        let recorded =
            i128::from(r.recorded) * i128::from(b - a) / i128::from((r.end - r.start).max(1));
        let recorded = i64::try_from(recorded).unwrap_or(b - a).clamp(0, b - a);
        match self.runs.last_mut() {
            Some(last) if a - last.1 < self.resolution => {
                // Footage held twice (two locations) is counted once.
                let overlap = (last.1.min(b) - a).max(0);
                last.1 = last.1.max(b);
                last.2 = (last.2 + recorded - overlap).clamp(0, last.1 - last.0);
            }
            _ => self.runs.push((a, b, recorded)),
        }
    }
}
#[cfg(test)]
fn summarize(
    mut parts: Vec<sw_store::Run>,
    start: i64,
    end: i64,
    resolution: i64,
) -> Vec<(i64, i64, i64)> {
    parts.sort_unstable_by_key(|r| r.start);
    let mut summary = Summary::new(start, end, resolution);
    for r in parts {
        summary.add(r);
    }
    summary.runs
}

/// A stream's earliest retained time and its summarized runs (start, end, recorded).
type StreamSummary = (Option<i64>, Vec<(i64, i64, i64)>);
/// Summarize one stream from every location's index: the runs of each location, oldest first, are merged by start as
/// they are read. A location that cannot be read, at the start of the stream or in the middle of it, is skipped for the
/// stream (a failure in the middle starts the stream again without it); None when no location could be read.
fn summarize_stream(
    indexes: &mut [sw_store::IndexReader],
    key: &sw_media::StreamKey,
    start: i64,
    end: i64,
    resolution: i64,
) -> Result<Option<StreamSummary>> {
    let mut skipped = vec![false; indexes.len()];
    loop {
        match summarize_once(indexes, &mut skipped, key, start, end, resolution) {
            Ok(summary) => return Ok(summary),
            Err((i, error)) => {
                eprintln!(
                    "coverage skips a storage location that failed while it was read: {error}"
                );
                skipped[i] = true;
            }
        }
    }
}

/// One attempt of `summarize_stream` over the locations not yet skipped. A location that cannot be opened is marked
/// skipped here; one that fails in the middle is returned, with its error, for the caller to skip and start again.
fn summarize_once(
    indexes: &mut [sw_store::IndexReader],
    skipped: &mut [bool],
    key: &sw_media::StreamKey,
    start: i64,
    end: i64,
    resolution: i64,
) -> std::result::Result<Option<StreamSummary>, (usize, sw_store::Error)> {
    let locations = indexes.len();
    let mut cursors = vec![];
    for (i, index) in indexes.iter_mut().enumerate() {
        if skipped[i] {
            continue;
        }
        match index.runs(key, start, end) {
            Ok(cursor) => cursors.push((i, cursor)),
            Err(error) => {
                eprintln!("coverage skips a storage location that cannot be read: {error}");
                skipped[i] = true;
            }
        }
    }
    if cursors.is_empty() && locations > 0 {
        return Ok(None);
    }
    let earliest = cursors.iter().filter_map(|(_, c)| c.earliest).min();
    let mut heads = vec![];
    for (i, cursor) in &mut cursors {
        heads.push(cursor.next_run().map_err(|e| (*i, e))?);
    }
    let mut summary = Summary::new(start, end, resolution);
    while let Some(n) = (0..heads.len())
        .filter(|&n| heads[n].is_some())
        .min_by_key(|&n| heads[n].map(|r| r.start))
    {
        if let Some(run) = heads[n].take() {
            summary.add(run);
        }
        let (i, cursor) = &mut cursors[n];
        heads[n] = cursor.next_run().map_err(|e| (*i, e))?;
    }
    Ok(Some((earliest, summary.runs)))
}

/// GET /coverage: runs of several cameras and streams at a coarse resolution, from the run tables only.
pub(crate) async fn summary(
    shared: Arc<super::Shared>,
    proof: super::http::Proof,
    q: SummaryRequest,
) -> Result<axum::response::Response> {
    use axum::response::IntoResponse;
    let cameras = q.cameras.clone();
    let (start, end, resolution) = (q.start, q.end, q.resolution);
    let mut streams = vec![];
    for kind in [sw_api::Profile::Main, sw_api::Profile::Sub] {
        if q.streams.iter().any(|s| {
            matches!(
                (s, &kind),
                (Some(sw_api::Profile::Main), sw_api::Profile::Main)
                    | (Some(sw_api::Profile::Sub), sw_api::Profile::Sub)
            )
        }) {
            streams.push(kind);
        }
    }
    let valid_streams = !streams.is_empty()
        && q.streams.len() == streams.len()
        && q.streams.iter().all(Option::is_some);
    let names = shared
        .read(move |c| {
            proof.read_only(c, |a| {
                let names = a.coverage_summary(&cameras, start, end, resolution)?;
                if !valid_streams {
                    return Err(Error::Rule("invalid_value"));
                }
                Ok(names)
            })
        })
        .await?;
    let readers = shared.recorder.archives()?;
    let mut wanted = vec![];
    for (id, name) in q.cameras.into_iter().zip(names) {
        for profile in &streams {
            let kind = match profile {
                sw_api::Profile::Main => sw_media::StreamKind::Main,
                sw_api::Profile::Sub => sw_media::StreamKind::Sub,
            };
            let key = sw_media::StreamKey::new(&name, kind).map_err(|_| Error::Unavailable)?;
            wanted.push((id.clone(), profile.clone(), key));
        }
    }
    let resolution_us = i64::try_from(resolution).map_err(|_| Error::Rule("invalid_value"))?;
    let items = shared
        .footage
        .run(crate::media::archive::ARCHIVE_WAIT, move || {
            // One connection per storage location for the whole request.
            let mut indexes = vec![];
            for reader in &readers {
                match reader.index_reader() {
                    Ok(index) => indexes.push(index),
                    Err(error) => {
                        eprintln!("coverage skips a storage location that cannot be read: {error}")
                    }
                }
            }
            if indexes.is_empty() && !readers.is_empty() {
                return Err(Error::Unavailable);
            }
            let mut items = vec![];
            for (camera_id, stream, key) in wanted {
                let (earliest, runs) =
                    summarize_stream(&mut indexes, &key, start, end, resolution_us)?
                        .ok_or(Error::Unavailable)?;
                let runs = runs
                    .into_iter()
                    .map(|(a, b, recorded)| {
                        Ok(sw_api::SummaryRun {
                            start_us: a.try_into()?,
                            end_us: b.try_into()?,
                            recorded_us: recorded.unsigned_abs().try_into()?,
                        })
                    })
                    .collect::<Result<_>>()?;
                items.push(sw_api::StreamCoverage {
                    camera_id,
                    stream,
                    earliest_us: earliest.map(TryInto::try_into).transpose()?,
                    runs,
                });
            }
            Ok(items)
        })
        .await?;
    Ok(axum::Json(sw_api::CoverageSummary {
        start_us: start.try_into()?,
        end_us: end.try_into()?,
        resolution_us: resolution.try_into()?,
        items,
    })
    .into_response())
}

#[cfg(test)]
mod summary_tests {
    use super::summarize;
    use sw_store::Run;

    fn run(start: i64, end: i64) -> Run {
        Run {
            start,
            end,
            recorded: end - start,
        }
    }

    #[test]
    fn gaps_shorter_than_the_resolution_close_and_short_runs_survive() {
        // Runs separated by 0.5 s, 5 s and 5 min gaps, then a 2 s run an hour later.
        let s = 1_000_000;
        let parts = vec![
            run(0, 60 * s),
            run(60 * s + s / 2, 120 * s),
            run(125 * s, 180 * s),
            run(480 * s, 540 * s),
            run(4_080 * s, 4_082 * s),
        ];
        let at = |resolution: i64| summarize(parts.clone(), 0, 10_000 * s, resolution);
        assert_eq!(
            at(s),
            vec![
                (0, 120 * s, 120 * s - s / 2),
                (125 * s, 180 * s, 55 * s),
                (480 * s, 540 * s, 60 * s),
                (4_080 * s, 4_082 * s, 2 * s)
            ]
        );
        assert_eq!(
            at(10 * s),
            vec![
                (0, 180 * s, 175 * s - s / 2),
                (480 * s, 540 * s, 60 * s),
                (4_080 * s, 4_082 * s, 2 * s)
            ]
        );
        assert_eq!(
            at(600 * s),
            vec![(0, 540 * s, 235 * s - s / 2), (4_080 * s, 4_082 * s, 2 * s)]
        );
        // Clipped to the interval: exact edges, recorded time in proportion.
        assert_eq!(
            summarize(parts.clone(), 30 * s, 150 * s, 10 * s),
            vec![(30 * s, 150 * s, 115 * s - s / 2)]
        );
        // The same footage from two locations is counted once.
        assert_eq!(
            summarize(vec![run(0, 60 * s), run(0, 60 * s)], 0, 100 * s, s),
            vec![(0, 60 * s, 60 * s)]
        );
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct CoverageQuery {
    pub stream: sw_api::Profile,
    pub start_us: sw_api::TimeUs,
    pub end_us: sw_api::TimeUs,
    pub limit: Option<u16>,
    pub cursor: Option<String>,
}

pub(crate) async fn coverage(
    shared: Arc<super::Shared>,
    proof: super::http::Proof,
    id: Id,
    q: CoverageQuery,
) -> Result<axum::response::Response> {
    use axum::response::IntoResponse;
    let start = q.start_us.into();
    let end = q.end_us.into();
    let (kind, profile) = match q.stream {
        sw_api::Profile::Main => (sw_media::StreamKind::Main, "main"),
        sw_api::Profile::Sub => (sw_media::StreamKind::Sub, "sub"),
    };
    let limit = q.limit.unwrap_or(50);
    // Checked only once the caller is authenticated and may see the camera, so bad input tells no one else anything.
    let in_range = (1..=200).contains(&limit);
    let query = Arc::new(sw_control::recording::Coverage {
        profile,
        start,
        end,
        limit: limit.into(),
    });
    let auth = proof.clone();
    let camera = id.clone();
    let cursor = q.cursor.clone();
    let bound = query.clone();
    let (name, at, expires) = shared
        .read(move |c| {
            auth.read_only(c, |a| {
                let start = a.coverage_start(&camera, &bound, cursor.as_deref())?;
                if !in_range {
                    return Err(Error::Rule("invalid_value"));
                }
                Ok(start)
            })
        })
        .await?;
    let readers = shared.recorder.archives()?;
    let key = sw_media::StreamKey::new(&name, kind).map_err(|_| Error::Unavailable)?;
    // On the footage threads with the archive's time limit, so a drive that stops answering costs a footage thread
    // for a while and the caller an `unavailable`, never a control database reader.
    let (items, next) = shared
        .footage
        .run(crate::media::archive::ARCHIVE_WAIT, move || {
            coverage_page(&readers, &key, at, end, limit.into())
        })
        .await?;
    let next_cursor = match next {
        Some(next) => Some(
            shared
                .read(move |c| {
                    proof.read_only(c, |a| a.coverage_cursor(&id, &query, next, expires))
                })
                .await?,
        ),
        None => None,
    };
    let items = items
        .into_iter()
        .map(serde_json::to_value)
        .collect::<serde_json::Result<_>>()?;
    Ok(axum::Json(sw_api::Page { items, next_cursor }).into_response())
}

#[cfg(test)]
mod failed_tests {
    use super::Recorder;
    use serde_json::{Value, json};
    use sw_api::{Id, Status, StorageFault};

    const FIRST: &str = "00000000-0000-4000-8000-000000000181";
    const SECOND: &str = "00000000-0000-4000-8000-000000000182";
    const UNSAMPLED: &str = "00000000-0000-4000-8000-000000000183";

    /// The status fixture with two mounted footage rows, FIRST then SECOND, both without a fault, published.
    fn published() -> (Recorder, Status) {
        let mut status: Status =
            serde_json::from_str(include_str!("../../sw-api/fixtures/status.json")).unwrap();
        let mut first = status.storage[0].clone();
        assert!(first.mounted && first.fault.is_none());
        first.id = Id::try_from(FIRST.to_owned()).unwrap();
        let mut second = first.clone();
        second.id = Id::try_from(SECOND.to_owned()).unwrap();
        status.storage = vec![first, second];
        let view = Recorder::default();
        view.measured(status.clone());
        (view, status)
    }

    fn fault() -> StorageFault {
        StorageFault {
            code: "io_error".into(),
            since_us: 1_800_000_000_000_000.try_into().unwrap(),
        }
    }

    fn rows(status: &Status) -> Vec<Value> {
        status
            .storage
            .iter()
            .map(|row| serde_json::to_value(row).unwrap())
            .collect()
    }

    /// During the exit grace period a sampled location's row, here the
    /// second, says it isn't there and why, from when; both components are failed and the first row is as sampled.
    #[test]
    fn a_failed_worker_marks_its_sampled_location_in_the_status() {
        let (view, sampled) = published();
        view.failed(&Id::try_from(SECOND.to_owned()).unwrap(), fault());
        let status = view.status().unwrap();
        assert_eq!(status.components["storage"], "failed");
        assert_eq!(status.components["recorder"], "failed");
        let mut expected = rows(&sampled);
        expected[1]["mounted"] = json!(false);
        expected[1]["fault"] = json!({"code": "io_error", "since_us": 1_800_000_000_000_000u64});
        assert_eq!(rows(&status), expected);
    }

    /// A location opened since the last sample has no row yet; its failure adds one, not
    /// mounted, every figure null as a not-mounted row's, with the fault. The sampled rows are unchanged.
    #[test]
    fn a_failed_worker_whose_location_has_no_row_yet_gets_one() {
        let (view, sampled) = published();
        view.failed(&Id::try_from(UNSAMPLED.to_owned()).unwrap(), fault());
        let status = view.status().unwrap();
        assert_eq!(status.components["storage"], "failed");
        let mut expected = rows(&sampled);
        expected.push(json!({
            "id": UNSAMPLED,
            "mounted": false,
            "used_bytes": null,
            "free_bytes": null,
            "footage_bytes": null,
            "write_bytes_per_second": null,
            "estimated_days": null,
            "volume_id": null,
            "footage_partial": true,
            "written_24h_bytes": null,
            "images_bytes": null,
            "fault": {"code": "io_error", "since_us": 1_800_000_000_000_000u64},
        }));
        assert_eq!(rows(&status), expected);
    }
}
