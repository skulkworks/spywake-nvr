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
    /// The time of the picture the worker has taken and isn't done with.
    writing: Option<(i64, i64)>,

    closed: bool,
    commit_on_close: bool,
}
#[derive(Default)]
pub struct Lane {
    pub(super) name: Arc<str>,
    pub sound: SoundLane,
    overflows: Arc<std::sync::atomic::AtomicU64>,
    queue: std::sync::Mutex<Backlog>,
    ready: std::sync::Condvar,
}
/// When a picture is, from its start to its end.
fn shown(f: &Frame) -> (i64, i64) {
    (f.wall, f.wall + i64::from(f.nominal) * 100 / 9)
}
impl Lane {
    pub fn new(
        name: Arc<str>,
        overflows: Arc<std::sync::atomic::AtomicU64>,
        works: Arc<SoundWorks>,
    ) -> Self {
        Self {
            name,
            sound: SoundLane::new(works),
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
    /// The archive name of its camera.
    pub(super) fn camera(&self) -> &str {
        self.name.split('/').next().unwrap_or_default()
    }
    /// Lets go of waiting sound from before `wall`, but for what belongs to pictures already given. Those may still be in the
    /// queue, which nothing of this is ever put into.
    pub fn forget_sound(&self, wall: i64) {
        let given = {
            let Ok(q) = self.queue.lock() else { return };
            let frames = q.events.iter().filter_map(|(_, e)| match e {
                Event::Frame(_, f) => Some(shown(f)),
                _ => None,
            });
            (frames.chain(q.writing)).reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        };
        self.sound.forget(wall, given);
    }
    /// How many things wait for the pictures' worker.
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.queue.lock().unwrap().events.len()
    }
    /// Whether pictures have waited this long for the drive.
    pub(super) fn behind(&self, limit: Duration) -> bool {
        let Ok(q) = self.queue.lock() else {
            return true;
        };
        q.events.front().is_some_and(|(t, _)| t.elapsed() > limit)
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
        // However this ends, the stream's sound ends with it.
        struct Ends<'a>(&'a SoundLane);
        impl Drop for Ends<'_> {
            fn drop(&mut self) {
                self.0.follow(None, false);
                self.0.close();
            }
        }
        let _ends = Ends(&self.sound);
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
                let mut q = self
                    .queue
                    .lock()
                    .map_err(|_| Error::State("queue poisoned"))?;
                q.writing = None;
                let (mut q, _) = self
                    .ready
                    .wait_timeout_while(q, Duration::from_millis(250), |q| {
                        q.events.is_empty() && !q.closed
                    })
                    .map_err(|_| Error::State("queue poisoned"))?;
                if let Some((_, e)) = q.events.pop_front() {
                    if let Event::Frame(_, f) = &e {
                        q.bytes -= sw_media::access_unit_bytes(f.data.len());
                        q.writing = Some(shown(f));
                    }
                    e
                } else if q.closed {
                    break q.commit_on_close;
                } else {
                    Event::Maintenance
                }
            };
            let picture = matches!(event, Event::Frame(..));
            let result = access.event(&mut segment, event);
            self.sound.follow(segment.as_ref(), picture);
            if let Err(error) = result {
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
