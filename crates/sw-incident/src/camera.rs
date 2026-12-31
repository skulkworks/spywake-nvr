//! Grouping of camera-side ONVIF events into `camera` incidents.
//!
//! Each mapped `camera_kind` (for example `"person"`, `"vehicle"`, `"motion"`, `"line_crossing"`,
//! `"intrusion"`) tracks its own open incident per camera while tracking active `(topic, source)`
//! pairs inside it:
//! - A `Start` or `Pulse` opens an incident with `camera_kind` and `topic` (as sent).
//! - An `End` removes that `(topic, source)` from the active set; a repeated end or an end for a
//!   source that isn't open is ignored. When every active source has ended, a 10-second merge
//!   grace window starts.
//! - Another event of the same `camera_kind` at or before `ended_at + 10 s` extends the same
//!   incident; an event at the exact end of the grace counts as inside.
//! - Without a matching end, 60 seconds after the last start/pulse event closes the incident.
//! - Camera incidents never emit recording cues or snapshots of their own.

use std::collections::{BTreeMap, BTreeSet};
use sw_geom::Us;
use uuid::Uuid;

/// Maximum duration without a matching end before an open `camera` incident closes (60 seconds).
pub const CAMERA_TIMEOUT_US: Us = 60_000_000;

/// Merge window after the last end within which an event of the same `camera_kind` extends the
/// same `camera` incident (10 seconds).
pub const CAMERA_MERGE_GAP_US: Us = 10_000_000;

/// Maximum number of distinct `(topic, source)` keys tracked simultaneously per open incident.
pub const MAX_TRACKED_SOURCES: usize = 64;

/// Terminal close reason for a `camera` incident.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraCloseReason {
    /// Activity ended normally (after grace or 60-second timeout).
    Ended,
    /// The camera events task stopped (setting turned off, auth failure, or camera removed).
    CameraEventsStopped,
    /// The server shut down or restarted.
    ServerRestart,
}

impl CameraCloseReason {
    /// Wire and storage `end_reason` string for this close reason.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::CameraEventsStopped => "camera_events_stopped",
            Self::ServerRestart => "server_restart",
        }
    }
}

/// Signal carried by a mapped camera event into [`CameraIncidents::event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraSignal {
    /// Property turned on or activity started.
    Start,
    /// Property turned off or deleted.
    End,
    /// Stateless event with no matching end signal.
    Pulse,
}

/// Snapshot of a `camera` incident emitted by [`CameraIncidents`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraIncidentState {
    /// Unique incident identifier.
    pub id: Uuid,
    /// Mapped camera event kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`).
    pub camera_kind: String,
    /// Raw ONVIF topic string as sent by the camera when this incident opened.
    pub topic: String,
    /// Incident start timestamp in microseconds.
    pub start_us: Us,
    /// Incident end timestamp in microseconds once closed, or `None` while open.
    pub end_us: Option<Us>,
    /// Earliest activity timestamp in microseconds.
    pub activity_start_us: Us,
    /// Latest activity timestamp in microseconds.
    pub activity_end_us: Us,
    /// Close reason once closed.
    pub close: Option<CameraCloseReason>,
}

/// Lifecycle transition produced by [`CameraIncidents`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraIncidentEvent {
    /// A new `camera` incident opened.
    Opened(CameraIncidentState),
    /// An open `camera` incident updated its activity end or was extended within the merge gap.
    Changed(CameraIncidentState),
    /// A `camera` incident closed.
    Closed(CameraIncidentState),
}

enum Slot {
    Active {
        state: CameraIncidentState,
        last_receive_us: Us,
        /// Internal-only `(canonical_topic, sorted raw (name, value) source pairs)` — never
        /// stored, printed, logged, or published.
        active_sources: BTreeSet<(String, Vec<(String, String)>)>,
    },
    Grace {
        state: CameraIncidentState,
        ended_receive_us: Us,
    },
}

/// Per-camera grouper for `camera`-kind incidents.
#[derive(Default)]
pub struct CameraIncidents {
    slots: BTreeMap<String, Slot>,
}

impl CameraIncidents {
    /// Create an empty grouper.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one mapped camera event where receive time and displayed event time are identical.
    pub fn event(
        &mut self,
        at_us: Us,
        camera_kind: &str,
        topic: &str,
        source: &[(String, String)],
        signal: CameraSignal,
        next_id: impl FnMut() -> Uuid,
    ) -> Vec<CameraIncidentEvent> {
        self.event_with_display(at_us, at_us, camera_kind, topic, source, signal, next_id)
    }

    /// Feed one mapped camera event received by the server at `receive_us`, with displayed event
    /// timestamp `display_us` (already clamped to `[receive_us - 60 s, receive_us]`).
    ///
    /// Liveness timers (the 10-second merge grace and 60-second active timeout) always run on
    /// `receive_us`; `display_us` is used only for the incident's displayed start and end. The
    /// raw source `(name, value)` pairs are kept strictly in memory for grouping and are never
    /// stored, printed, logged, or published on [`CameraIncidentState`].
    #[allow(clippy::too_many_arguments)]
    pub fn event_with_display(
        &mut self,
        receive_us: Us,
        display_us: Us,
        camera_kind: &str,
        topic: &str,
        source: &[(String, String)],
        signal: CameraSignal,
        mut next_id: impl FnMut() -> Uuid,
    ) -> Vec<CameraIncidentEvent> {
        let mut out = Vec::new();
        // Check whether an existing slot for this camera_kind has already timed out or passed the
        // 10-second merge gap (by receive time) before handling the new event.
        if let Some(slot) = self.slots.get(camera_kind) {
            let expired = match slot {
                Slot::Active {
                    last_receive_us, ..
                } => receive_us >= last_receive_us.saturating_add(CAMERA_TIMEOUT_US),
                Slot::Grace {
                    ended_receive_us, ..
                } => receive_us > ended_receive_us.saturating_add(CAMERA_MERGE_GAP_US),
            };
            if expired
                && let Some(closed) = self.close_slot(camera_kind, false, CameraCloseReason::Ended)
            {
                out.push(CameraIncidentEvent::Closed(closed));
            }
        }

        let mut source_pairs: Vec<(String, String)> = source.to_vec();
        source_pairs.sort();
        let source_key = (topic.to_owned(), source_pairs);
        match signal {
            CameraSignal::Start | CameraSignal::Pulse => {
                match self.slots.remove(camera_kind) {
                    Some(Slot::Active {
                        mut state,
                        mut last_receive_us,
                        mut active_sources,
                    }) => {
                        let prev_end = state.activity_end_us;
                        state.activity_end_us = state.activity_end_us.max(display_us);
                        last_receive_us = last_receive_us.max(receive_us);
                        if signal == CameraSignal::Start
                            && active_sources.len() < MAX_TRACKED_SOURCES
                        {
                            active_sources.insert(source_key);
                        }
                        if state.activity_end_us != prev_end {
                            out.push(CameraIncidentEvent::Changed(state.clone()));
                        }
                        self.slots.insert(
                            camera_kind.to_owned(),
                            Slot::Active {
                                state,
                                last_receive_us,
                                active_sources,
                            },
                        );
                    }
                    Some(Slot::Grace { mut state, .. }) => {
                        // At or within 10 s of the last end (by receive time): extend the same incident.
                        state.activity_end_us = state.activity_end_us.max(display_us);
                        let mut active_sources = BTreeSet::new();
                        if signal == CameraSignal::Start
                            && active_sources.len() < MAX_TRACKED_SOURCES
                        {
                            active_sources.insert(source_key);
                        }
                        out.push(CameraIncidentEvent::Changed(state.clone()));
                        self.slots.insert(
                            camera_kind.to_owned(),
                            Slot::Active {
                                state,
                                last_receive_us: receive_us,
                                active_sources,
                            },
                        );
                    }
                    None => {
                        let state = CameraIncidentState {
                            id: next_id(),
                            camera_kind: camera_kind.to_owned(),
                            topic: topic.to_owned(),
                            start_us: display_us,
                            end_us: None,
                            activity_start_us: display_us,
                            activity_end_us: display_us,
                            close: None,
                        };
                        let mut active_sources = BTreeSet::new();
                        if signal == CameraSignal::Start
                            && active_sources.len() < MAX_TRACKED_SOURCES
                        {
                            active_sources.insert(source_key);
                        }
                        out.push(CameraIncidentEvent::Opened(state.clone()));
                        self.slots.insert(
                            camera_kind.to_owned(),
                            Slot::Active {
                                state,
                                last_receive_us: receive_us,
                                active_sources,
                            },
                        );
                    }
                }
            }
            CameraSignal::End => {
                // Ignore End when no active slot exists, when already in Grace, or when this
                // source was never opened (including duplicate Ends).
                let is_open_source = matches!(
                    self.slots.get(camera_kind),
                    Some(Slot::Active { active_sources, .. }) if active_sources.contains(&source_key)
                );
                if !is_open_source {
                    return out;
                }
                if let Some(Slot::Active {
                    mut state,
                    last_receive_us,
                    mut active_sources,
                }) = self.slots.remove(camera_kind)
                {
                    let prev_end = state.activity_end_us;
                    state.activity_end_us = state.activity_end_us.max(display_us);
                    active_sources.remove(&source_key);
                    if state.activity_end_us != prev_end {
                        out.push(CameraIncidentEvent::Changed(state.clone()));
                    }
                    if active_sources.is_empty() {
                        self.slots.insert(
                            camera_kind.to_owned(),
                            Slot::Grace {
                                state,
                                ended_receive_us: receive_us,
                            },
                        );
                    } else {
                        self.slots.insert(
                            camera_kind.to_owned(),
                            Slot::Active {
                                state,
                                last_receive_us,
                                active_sources,
                            },
                        );
                    }
                }
            }
        }
        out
    }

    /// Advance timers to `now_us` (server receive clock), closing any incident whose 60-second
    /// active limit or 10-second post-end merge gap has elapsed.
    ///
    /// An instant at exactly the end of the grace (`now_us == ended_receive_us + 10 s`) counts as
    /// inside and does not close; the caller processes events before ticks at the same instant.
    pub fn tick(&mut self, now_us: Us) -> Vec<CameraIncidentEvent> {
        let due: Vec<String> = self
            .slots
            .iter()
            .filter_map(|(kind, slot)| {
                let expired = match slot {
                    Slot::Active {
                        last_receive_us, ..
                    } => now_us >= last_receive_us.saturating_add(CAMERA_TIMEOUT_US),
                    Slot::Grace {
                        ended_receive_us, ..
                    } => now_us > ended_receive_us.saturating_add(CAMERA_MERGE_GAP_US),
                };
                expired.then(|| kind.clone())
            })
            .collect();
        let mut out = Vec::with_capacity(due.len());
        for kind in due {
            if let Some(closed) = self.close_slot(&kind, false, CameraCloseReason::Ended) {
                out.push(CameraIncidentEvent::Closed(closed));
            }
        }
        out
    }

    /// Close all open or grace-window incidents immediately (for setting off, auth failure,
    /// camera removal, or server shutdown). Each incident's `end_us` is its last event's displayed
    /// time.
    pub fn close_all(&mut self, reason: CameraCloseReason) -> Vec<CameraIncidentEvent> {
        let kinds: Vec<String> = self.slots.keys().cloned().collect();
        let mut out = Vec::with_capacity(kinds.len());
        for kind in kinds {
            if let Some(closed) = self.close_slot(&kind, true, reason) {
                out.push(CameraIncidentEvent::Closed(closed));
            }
        }
        out
    }

    /// Whether any `camera` incident is currently open or in its merge grace window.
    pub fn has_open(&self) -> bool {
        !self.slots.is_empty()
    }

    /// Number of currently tracked active sources for `camera_kind` (0 if closed or in grace).
    pub fn tracked_source_count(&self, camera_kind: &str) -> usize {
        match self.slots.get(camera_kind) {
            Some(Slot::Active { active_sources, .. }) => active_sources.len(),
            _ => 0,
        }
    }

    fn close_slot(
        &mut self,
        camera_kind: &str,
        use_last_event_time: bool,
        reason: CameraCloseReason,
    ) -> Option<CameraIncidentState> {
        let slot = self.slots.remove(camera_kind)?;
        let mut state = match slot {
            Slot::Active {
                mut state,
                last_receive_us,
                ..
            } => {
                let end = if use_last_event_time {
                    state.activity_end_us
                } else {
                    last_receive_us
                        .saturating_add(CAMERA_TIMEOUT_US)
                        .max(state.activity_end_us)
                };
                state.end_us = Some(end);
                state
            }
            Slot::Grace { mut state, .. } => {
                state.end_us = Some(state.activity_end_us);
                state
            }
        };
        state.close = Some(reason);
        Some(state)
    }
}
