//! A bounded producer queue and one worker per stream.
use super::*;

/// Maximum queued bytes per stream lane: the 56 MiB pre-roll ring bound plus 16 MiB of live headroom (72 MiB),
/// charged the same way as the ring (payload plus `AccessUnit` header) so a complete pre-roll never overflows on
/// picture count. Pre-roll frames share `Bytes` buffers with the packet bus.
const MAX_QUEUE_BYTES: usize = sw_media::MAX_STREAM_BYTES + 16 * 1024 * 1024;

#[derive(Default)]
struct Backlog {
    events: std::collections::VecDeque<(Instant, Event)>,
    bytes: usize,
    wait_key: bool,

    closed: bool,
    commit_on_close: bool,
}
#[derive(Default)]
pub struct Lane {
    overflows: Arc<std::sync::atomic::AtomicU64>,
    queue: std::sync::Mutex<Backlog>,
    ready: std::sync::Condvar,
}
impl Lane {
    pub fn new(overflows: Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self {
            overflows,
            ..Default::default()
        }
    }
    pub fn send(&self, event: Event) -> Result<()> {
        let mut q = self
            .queue
            .lock()
            .map_err(|_| Error::State("queue poisoned"))?;
        ensure!(!q.closed, "storage queue closed");
        let now = Instant::now();
        if let Event::Frame(name, f) = &event {
            let charged = sw_media::access_unit_bytes(f.data.len());
            if !q.wait_key
                && (q.bytes.saturating_add(charged) > MAX_QUEUE_BYTES
                    || q.events
                        .front()
                        .is_some_and(|(t, _)| t.elapsed() > Duration::from_secs(8)))
            {
                self.overflows
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                q.events.clear();
                q.bytes = 0;
                q.wait_key = true;
                q.events
                    .push_back((now, Event::Discontinuity(name.clone(), 0)));
                eprintln!("{name}: storage queue overflow, waiting for a keyframe");
                self.ready.notify_one();
            }
            if q.wait_key && (!f.key || charged > MAX_QUEUE_BYTES) {
                return Ok(());
            }
            q.wait_key = false;
            q.bytes += charged;
        }
        q.events.push_back((now, event));
        self.ready.notify_one();
        Ok(())
    }
    pub(super) fn drain(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.commit_on_close = true;
            q.closed = true;
            self.ready.notify_one();
        }
    }
    pub fn shutdown(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.closed = true;
            self.ready.notify_one();
        }
    }
    pub fn run(&self, core: &std::sync::Mutex<Store>) -> Result<()> {
        let mut segment: Option<Segment> = None;
        let mut access = Access(core);
        // The stream counts as recording while its worker holds an open segment.
        let mut recording: Option<Arc<str>> = None;
        let mut note = |access: &mut Access<'_>, now: Option<Arc<str>>| -> Result<()> {
            if now != recording {
                access.with(|core| {
                    if let Some(name) = &recording {
                        core.recording.remove(name);
                    }
                    if let Some(name) = &now {
                        core.recording.insert(name.clone());
                    }
                    core.footage_generation += 1;
                    Ok(())
                })?;
                recording = now;
            }
            Ok(())
        };
        let commit = loop {
            let event = {
                let q = self
                    .queue
                    .lock()
                    .map_err(|_| Error::State("queue poisoned"))?;
                let (mut q, _) = self
                    .ready
                    .wait_timeout_while(q, Duration::from_millis(250), |q| {
                        q.events.is_empty() && !q.closed
                    })
                    .map_err(|_| Error::State("queue poisoned"))?;
                if let Some((_, e)) = q.events.pop_front() {
                    if let Event::Frame(_, f) = &e {
                        q.bytes -= sw_media::access_unit_bytes(f.data.len());
                    }
                    e
                } else if q.closed {
                    break q.commit_on_close;
                } else {
                    Event::Maintenance
                }
            };
            if let Err(error) = access.event(&mut segment, event) {
                eprintln!("stream storage: {error}");
                access.with(|core| {
                    core.stats.storage_errors += 1;
                    Ok(())
                })?;
            }
            note(&mut access, segment.as_ref().map(|s| s.stream.clone()))?;
        };
        note(&mut access, None)?;
        if let Some(mut s) = segment
            && let Err(error) = access.close(&mut s)
        {
            access.with(|c| {
                c.stats.storage_errors += 1;
                Ok(())
            })?;
            if commit {
                return Err(error);
            }
            eprintln!("final fragment: {error:#}");
        }
        if commit {
            access.with(Store::commit)?;
        }
        Ok(())
    }
}
