// What the camera screen's timeline dock rests on, as plain functions, so it is tested without a browser: the view the
// track shows and whether it is live (following now, a release, going live, zooming), what the status says, what the
// overlay's state chip says once the playhead has left live, the plain line the dock shows in the states of design
// camera view, and how often now moves. The track, its gestures and its card are the timeline
// package's (`timeline/PreviewTrack.svelte`); everything here feeds it.
import type { Footage } from '../lib/sw/api';
import type { Tone } from './tile-state';
import type { CoverageStatus } from './timeline/coverage-loader';
import { shouldSnapToLive } from './timeline/snap';
import { formatDayLabel, formatTime, localDateTimeToUtcUs } from './timeline/timezone';
import { motionWakeDelayMs } from './timeline/track-redraw';
import { clamp, HOUR_US, MIN_US } from './timeline/units';
import { createTimelineView, FIXED_PLAYHEAD_FRACTION, TRACK_FIT_MARGIN, zoomViewAroundPlayhead, type TimelineLayout, type TimelineView } from './timeline/view';
import { clampSpanUs, DEFAULT_SPAN_US, sliderPositionToSpanUs, spanUsToSliderPosition } from './timeline/zoom';

/** The view the track shows and whether it is live: following now, the playhead on now. */
export type DockTimeline = { readonly live: boolean; readonly view: TimelineView };

/** The live view: the fixed model's playhead (three quarters along) on now, at the span and width given. */
export function liveView(nowUs: number, spanUs: number, widthPx: number): TimelineView {
  return createTimelineView({ model: 'fixed', playheadUs: nowUs, spanUs, widthPx });
}

/** A timeline as it starts: live, at the default span (1 h). */
export function startTimeline(nowUs: number, widthPx: number, spanUs = DEFAULT_SPAN_US): DockTimeline {
  return { live: true, view: liveView(nowUs, spanUs, widthPx) };
}

/** While live, the view follows now at its span; otherwise it stays where it is. */
export function followNow(timeline: DockTimeline, nowUs: number): DockTimeline {
  if (!timeline.live || timeline.view.playheadUs === Math.round(nowUs)) return timeline;
  return { live: true, view: liveView(nowUs, timeline.view.spanUs, timeline.view.widthPx) };
}

/** Back to live: the playhead and the view to now, at the span the view has. */
export function goLive(timeline: DockTimeline, nowUs: number): DockTimeline {
  return { live: true, view: liveView(nowUs, timeline.view.spanUs, timeline.view.widthPx) };
}

/** How a gesture on the track ended: committed at a time, or let go at the live edge. */
export type Release = { readonly kind: 'commit'; readonly timeUs: number } | { readonly kind: 'live' };

/**
 * After a drag, a glide, a tap or a wheel pan ends ("Release"): let go at the live edge (within
 * `liveSnapDistanceUs` of now, or past it) it goes live; anywhere else the playhead stays where it was let go and the
 * view stops following now. The track's gestures already turn a release at the edge into going live; this says the
 * same for a commit that arrives that near, so the rule holds whichever way the release is told.
 */
export function released(timeline: DockTimeline, release: Release, nowUs: number): DockTimeline {
  const { view } = timeline;
  if (release.kind === 'live' || shouldSnapToLive(release.timeUs, nowUs, view.spanUs, view.widthPx)) return goLive(timeline, nowUs);
  return { live: false, view: createTimelineView({ model: 'fixed', playheadUs: release.timeUs, spanUs: view.spanUs, widthPx: view.widthPx }) };
}

/**
 * Away from live with the playhead at `timeUs`: the time of the recorded picture on screen (after a seek, while
 * playing, after a step). The span and width stay; nothing snaps to live here (turning live is the playback's call).
 */
export function recordedAt(timeline: DockTimeline, timeUs: number): DockTimeline {
  const { view } = timeline;
  if (!timeline.live && view.playheadUs === Math.round(timeUs)) return timeline;
  return { live: false, view: createTimelineView({ model: 'fixed', playheadUs: timeUs, spanUs: view.spanUs, widthPx: view.widthPx }) };
}

/**
 * The view at a new span, from the slider, − or +: live, the live view at that span; otherwise around the playhead,
 * whose time never moves with a zoom ("Zoom slider").
 */
export function zoomed(timeline: DockTimeline, spanUs: number, nowUs: number): DockTimeline {
  const { view } = timeline;
  if (timeline.live) return { live: true, view: liveView(nowUs, spanUs, view.widthPx) };
  return { live: false, view: zoomViewAroundPlayhead(view, spanUs, nowUs) };
}

/**
 * The time playback starts from when picking an event (first picture that exists): exact `startUs` normally,
 * clamped up to `oldestUs` when the event started before the oldest retained footage but runs on into kept footage,
 * and left at `startUs` (before-oldest, not played) when the event already ended at or before `oldestUs`.
 */
export function pickedEventStartUs(
  event: { readonly startUs: number; readonly endUs: number | null; readonly active?: boolean },
  oldestUs: number | null,
): number {
  if (oldestUs !== null && event.startUs < oldestUs) {
    if (event.active || event.endUs === null || event.endUs > oldestUs) return oldestUs;
  }
  return event.startUs;
}

/** A row's bounds for fitting it into the view: its first clip's start, its last clip's end (null or `active` while open). */
export type RowBounds = { readonly startUs: number; readonly endUs: number | null; readonly active?: boolean };

/**
 * The span an event's row is watched at: the smallest that shows all of it with the playhead where it is. The playhead
 * stays at FIXED_PLAYHEAD_FRACTION of the track, so the row's end must fit in the part to its right and its start in
 * the part to its left, each less a margin. An open row runs to `nowUs`. Within the zoom's bounds.
 */
export function visitSpanUs(playheadUs: number, row: RowBounds, nowUs: number): number {
  const endUs = row.active || row.endUs == null
    ? Math.max(row.startUs, row.endUs ?? row.startUs, nowUs)
    : Math.max(row.startUs, row.endUs);
  const right = Math.max(0, endUs - playheadUs) / (1 - FIXED_PLAYHEAD_FRACTION - TRACK_FIT_MARGIN);
  const left = Math.max(0, playheadUs - row.startUs) / (FIXED_PLAYHEAD_FRACTION - TRACK_FIT_MARGIN);
  return clampSpanUs(Math.ceil(Math.max(right, left)));
}

/** An event as it is opened: its own start and its row's end, and the row's start where the event is a later clip of it. */
export type PickedEvent = RowBounds & { readonly rowStartUs?: number };

/**
 * An event opened from the list or a mark: leaves live, with the playhead at its first
 * available picture (`pickedEventStartUs`, no padding) and its whole row in view.
 */
export function pickedEventView(timeline: DockTimeline, event: PickedEvent, nowUs: number, oldestUs: number | null = null): DockTimeline {
  const playheadUs = pickedEventStartUs(event, oldestUs);
  const row = { startUs: Math.min(event.rowStartUs ?? event.startUs, event.startUs), endUs: event.endUs, active: event.active };
  const spanUs = visitSpanUs(playheadUs, row, nowUs);
  return { live: false, view: createTimelineView({ model: 'fixed', playheadUs, spanUs, widthPx: timeline.view.widthPx }) };
}

/** Label for the Go live button and picture chip: includes the count of events that opened since leaving live. */
export function goLiveLabel(arrivalsCount: number): string {
  return arrivalsCount > 0 ? `Go live · ${arrivalsCount}` : 'Go live';
}

/** The view at the track's measured width; the times stay where they are. */
export function atWidth(timeline: DockTimeline, widthPx: number): DockTimeline {
  if (!(widthPx > 0) || timeline.view.widthPx === widthPx) return timeline;
  return { ...timeline, view: { ...timeline.view, widthPx } };
}

/**
 * The zoom slider's steps: an input of range 0 to `SLIDER_STEPS`, logarithmic in the span (`zoom.ts`). The longest span
 * is at 0, so the slider's right end, beside Zoom in, is the closest view.
 */
export const SLIDER_STEPS = 1_000;

/** The slider's value for a span: where the track's zoom puts it, so the two stay in step whichever moved. */
export function sliderValue(spanUs: number): number {
  return SLIDER_STEPS - Math.round(spanUsToSliderPosition(spanUs) * SLIDER_STEPS);
}

/** The span for a slider value. */
export function sliderSpanUs(value: number): number {
  return sliderPositionToSpanUs(1 - (Number.isFinite(value) ? value : SLIDER_STEPS) / SLIDER_STEPS);
}

/** The six spans offered by the span label's menu. */
export const SPAN_PRESETS_US: readonly number[] = [5 * MIN_US, 15 * MIN_US, HOUR_US, 4 * HOUR_US, 12 * HOUR_US, 24 * HOUR_US];

/** The status at the dock's left: the time of the picture on screen, seconds always shown, and the day under it. */
export type DockStatus = {
  readonly time: string;
  readonly day: string;
  /** live: muted, the edge says LIVE. recorded: in recorded blue. */
  readonly tone: 'live' | 'recorded';
};

/**
 * What the status says: while a gesture scrubs, the time under the playhead, as it moves; while live, now; otherwise
 * the time the playhead was let go at. In the server's time zone, with the day of that time ("Today", "Yesterday",
 * "Fri 11").
 */
export function dockStatus(input: { live: boolean; scrubUs: number | null; playheadUs: number; nowUs: number; timeZone: string }): DockStatus {
  const { live, scrubUs, playheadUs, nowUs, timeZone } = input;
  const at = scrubUs ?? (live ? nowUs : playheadUs);
  return {
    time: formatTime(at, timeZone, true),
    day: formatDayLabel(at, nowUs, timeZone),
    tone: scrubUs === null && live ? 'live' : 'recorded',
  };
}

/** The overlay's state chip. */
export type OverlayChip = {
  readonly text: string;
  readonly tone: Tone | 'recorded';
  readonly pulse: boolean;
  /** A recording's: its day when that isn't today ("Yesterday"), its time, and all of it as it is read out. The apps have the same (`RecordedStamp`). */
  readonly recorded?: { readonly day: string | null; readonly time: string; readonly spoken: string };
};

/**
 * The overlay's state chip: the camera's live state while the timeline is live; once the playhead
 * has left live, the time it stands at, in recorded blue, with the day before it when that is not today.
 */
export function overlayChip(
  live: Pick<OverlayChip, 'tone' | 'pulse'> & { chip: string },
  recorded: { timeUs: number; nowUs: number; timeZone: string } | null,
): OverlayChip {
  if (!recorded) return { text: live.chip, tone: live.tone, pulse: live.pulse };
  const day = formatDayLabel(recorded.timeUs, recorded.nowUs, recorded.timeZone);
  const time = formatTime(recorded.timeUs, recorded.timeZone, true);
  const text = day === 'Today' ? time : `${day} ${time}`;
  const spoken = `Recorded ${day === 'Yesterday' ? `yesterday ${time}` : text}`;
  return { text, tone: 'recorded', pulse: false, recorded: { day: day === 'Today' ? null : day, time, spoken } };
}

/**
 * What the screen knows of the camera's recordings from the mirror: `unknown` while it cannot tell (the server does
 * not publish footage entries, or the first snapshot has not arrived), `none` when the camera has no entry (nothing
 * kept and not recording), else its entry.
 */
export type Recording = { readonly kind: 'unknown' } | { readonly kind: 'none' } | { readonly kind: 'entry'; readonly footage: Footage };

export function recordingOf(footageMirror: boolean, entries: ReadonlyMap<string, Footage> | null, cameraId: string): Recording {
  if (!footageMirror || entries === null) return { kind: 'unknown' };
  const footage = entries.get(cameraId);
  return footage && (footage.main || footage.sub) ? { kind: 'entry', footage } : { kind: 'none' };
}

/** Recording counts as just started while its oldest footage is younger than this. */
export const JUST_STARTED_US = 10 * MIN_US;

/** A plain line in the dock: why the track shows what it shows, and what can be done. */
export type DockNote = {
  readonly kind: 'recording-off' | 'nothing-recorded' | 'just-started' | 'not-found' | 'signed-out' | 'failed-days';
  readonly text: string;
  /** retry: make a new loader. reload-days: ask for the refused days again. */
  readonly action: 'retry' | 'reload-days' | null;
};

export type DockNoteInput = {
  readonly recording: Recording;
  /** The camera's live stream is live by its health (either stream), or null while its health is not in yet. */
  readonly streamLive: boolean | null;
  /** The coverage loader's status, or null when there is none. */
  readonly status: CoverageStatus | null;
  /** Local days the server refused (the loader's `failedDays`). */
  readonly failedDays: ReadonlySet<string>;
  readonly nowUs: number;
  readonly timeZone: string;
};

/**
 * The dock's line, or null for none ("Camera view"). In order: the loader stopped (the server said
 * this camera's footage is not there for this device, or the session ended), days the server refused, no recordings
 * at all, recording only just begun. A camera with no footage entry whose stream is live is not being recorded, so
 * recording is off for it; one that is not live may simply not have sent a picture yet, so that is said more plainly.
 * Until its health is in, neither is said.
 */
export function dockNote(input: DockNoteInput): DockNote | null {
  const { recording, streamLive, status, failedDays, nowUs, timeZone } = input;
  if (status?.kind === 'stopped') {
    return status.reason === 'not_found'
      ? { kind: 'not-found', text: 'The server has no recordings of this camera for this device.', action: 'retry' }
      : { kind: 'signed-out', text: 'Sign in again to see the recordings.', action: null };
  }
  if (failedDays.size > 0) {
    const days = [...failedDays].sort();
    const which = days.length === 1 ? formatDayLabel(dayNoonUs(days[0], timeZone), nowUs, timeZone) : `${days.length} days`;
    return { kind: 'failed-days', text: `The server refused the recordings for ${which}.`, action: 'reload-days' };
  }
  if (recording.kind === 'none') {
    if (streamLive === null) return null;
    return streamLive
      ? { kind: 'recording-off', text: 'Recording is off for this camera · live only', action: null }
      : { kind: 'nothing-recorded', text: 'Nothing recorded for this camera · live only', action: null };
  }
  if (recording.kind === 'entry') {
    const { main, sub } = recording.footage;
    const recordingNow = main?.recording_since_us != null || sub?.recording_since_us != null;
    const earliest = Math.min(main?.earliest_us ?? Infinity, sub?.earliest_us ?? Infinity);
    const age = nowUs - earliest;
    if (recordingNow && Number.isFinite(earliest) && age >= 0 && age < JUST_STARTED_US) {
      const minutes = Math.floor(age / MIN_US);
      const when = minutes === 0 ? 'just now' : `${minutes} min ago`;
      return { kind: 'just-started', text: `Recording started ${when}`, action: null };
    }
  }
  return null;
}

/** Noon of a local day key (YYYY-MM-DD) in the server's zone: a time on that day, for its label. */
function dayNoonUs(key: string, timeZone: string): number {
  const [year, month, day] = key.split('-').map(Number);
  return localDateTimeToUtcUs({ year, month, day }, 12, 0, 0, timeZone);
}

/** Key that changes whenever phone portrait toggles or ⋯ moves between the zoom and actions rows. */
export function dockMenuLayoutKey(phonePortrait: boolean, arrangement: TimelineLayout): string {
  const moreInZoom = arrangement === 'narrow' && !phonePortrait;
  return `${phonePortrait ? 'phone' : 'std'}:${moreInZoom ? 'zoom' : 'actions'}`;
}

/** Now moves at least this often while the dock shows (the status shows seconds) and at most this often. */
export const NOW_TICK_MAX_MS = 1_000;
export const NOW_TICK_MIN_MS = 16;

/**
 * How long until now should move again, at `nowMs` on the clock: when the track's picture would have moved half a
 * device pixel (`motionWakeDelayMs`), or the next whole second for the status, whichever comes first, and never
 * sooner than a frame. Before the track is measured, a tenth of a second.
 */
export function nowTickDelayMs(spanUs: number, widthPx: number, devicePixelRatio: number, nowMs: number): number {
  const toSecond = NOW_TICK_MAX_MS - (((nowMs % NOW_TICK_MAX_MS) + NOW_TICK_MAX_MS) % NOW_TICK_MAX_MS) + 1;
  const motion = widthPx > 0 ? motionWakeDelayMs(spanUs, widthPx, devicePixelRatio > 0 ? devicePixelRatio : 1) : 100;
  return clamp(Math.min(motion, toSecond), NOW_TICK_MIN_MS, NOW_TICK_MAX_MS);
}
