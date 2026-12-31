import { describe, expect, it } from 'vitest';
import type { Footage } from '../src/lib/sw/api';
import {
  atWidth,
  dockMenuLayoutKey,
  dockNote,
  dockStatus,
  followNow,
  goLive,
  goLiveLabel,
  JUST_STARTED_US,
  liveView,
  NOW_TICK_MAX_MS,
  NOW_TICK_MIN_MS,
  nowTickDelayMs,
  overlayChip,
  pickedEventStartUs,
  pickedEventView,
  recordingOf,
  recordedAt,
  released,
  SLIDER_STEPS,
  sliderSpanUs,
  sliderValue,
  SPAN_PRESETS_US,
  startTimeline,
  zoomed,
  type DockNoteInput,
  type DockTimeline,
} from '../src/ui/camera-dock';
import { createTimelineView } from '../src/ui/timeline/view';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { liveSnapDistanceUs } from '../src/ui/timeline/snap';
import { DEFAULT_SPAN_US, formatSpanLabel, SPAN_MAX_US, SPAN_MIN_US, zoomInSpanUs, zoomOutSpanUs } from '../src/ui/timeline/zoom';

/** Monday 14 December 2026, 15:30:45 UTC. */
const NOW = Date.UTC(2026, 11, 14, 15, 30, 45) * 1_000;
const WIDTH = 1_000;

describe('the timeline while live', () => {
  it('starts live at an hour, the playhead on now three quarters along', () => {
    const t = startTimeline(NOW, WIDTH);
    expect(t.live).toBe(true);
    expect(t.view).toMatchObject({ playheadUs: NOW, spanUs: DEFAULT_SPAN_US, widthPx: WIDTH, startUs: NOW - 0.75 * HOUR_US, endUs: NOW + 0.25 * HOUR_US });
  });

  it('follows now while live, at the span it has', () => {
    const t = zoomed(startTimeline(NOW, WIDTH), 10 * MIN_US, NOW);
    const later = followNow(t, NOW + 5 * SEC_US);
    expect(later.view).toEqual(liveView(NOW + 5 * SEC_US, 10 * MIN_US, WIDTH));
    expect(followNow(later, NOW + 5 * SEC_US)).toBe(later);
  });

  it('stays where it was let go once not live', () => {
    const t = released(startTimeline(NOW, WIDTH), { kind: 'commit', timeUs: NOW - 20 * MIN_US }, NOW);
    expect(followNow(t, NOW + 60 * SEC_US)).toBe(t);
  });

  it('takes the track’s measured width and keeps its times', () => {
    const t = startTimeline(NOW, 1);
    const measured = atWidth(t, 640);
    expect(measured.view).toMatchObject({ widthPx: 640, playheadUs: NOW, startUs: t.view.startUs });
    expect(atWidth(measured, 640)).toBe(measured);
    expect(atWidth(measured, 0)).toBe(measured);
  });
});

describe('letting go of the track and the snap back to live', () => {
  const live = startTimeline(NOW, WIDTH);
  const snap = liveSnapDistanceUs(DEFAULT_SPAN_US, WIDTH);
  it.each([
    ['20 min back: stays there, not live', NOW - 20 * MIN_US, false, NOW - 20 * MIN_US],
    ['yesterday: stays there', NOW - 26 * HOUR_US, false, NOW - 26 * HOUR_US],
    ['just past the snap distance: stays there', NOW - snap - 1, false, NOW - snap - 1],
    ['at the snap distance: live', NOW - snap, true, NOW],
    ['a second back: live', NOW - SEC_US, true, NOW],
    ['on now: live', NOW, true, NOW],
    ['past now: live', NOW + MIN_US, true, NOW],
  ] as const)('released %s', (_, timeUs, isLive, playhead) => {
    const t = released(live, { kind: 'commit', timeUs }, NOW);
    expect(t.live).toBe(isLive);
    expect(t.view.playheadUs).toBe(playhead);
    expect(t.view.spanUs).toBe(DEFAULT_SPAN_US);
    expect(t.view.widthPx).toBe(WIDTH);
  });

  it('a release the track tells as live goes live', () => {
    const away = released(live, { kind: 'commit', timeUs: NOW - HOUR_US }, NOW);
    const t = released(away, { kind: 'live' }, NOW + SEC_US);
    expect(t).toEqual({ live: true, view: liveView(NOW + SEC_US, DEFAULT_SPAN_US, WIDTH) });
  });

  it('the snap distance grows with the span', () => {
    const wide = zoomed(live, 24 * HOUR_US, NOW);
    expect(released(wide, { kind: 'commit', timeUs: NOW - 20 * MIN_US }, NOW).live).toBe(true);
    const close = zoomed(live, 5 * MIN_US, NOW);
    expect(released(close, { kind: 'commit', timeUs: NOW - 20 * SEC_US }, NOW).live).toBe(false);
  });

  it('the playhead follows the recorded picture on screen, even within the snap distance, at the span it has', () => {
    const away = zoomed(released(live, { kind: 'commit', timeUs: NOW - 3 * HOUR_US }, NOW), 2 * HOUR_US, NOW);
    const t = recordedAt(away, NOW - 3 * HOUR_US + 400_000);
    expect(t.live).toBe(false);
    expect(t.view).toMatchObject({ playheadUs: NOW - 3 * HOUR_US + 400_000, spanUs: 2 * HOUR_US, widthPx: WIDTH });
    expect(recordedAt(t, NOW - 3 * HOUR_US + 400_000)).toBe(t);
    expect(recordedAt(live, NOW - SEC_US)).toMatchObject({ live: false, view: { playheadUs: NOW - SEC_US } });
  });

  it('Go live returns the playhead and the view to now at the span the view has', () => {
    const away = zoomed(released(live, { kind: 'commit', timeUs: NOW - 3 * HOUR_US }, NOW), 2 * HOUR_US, NOW);
    expect(goLive(away, NOW + 2 * SEC_US)).toEqual({ live: true, view: liveView(NOW + 2 * SEC_US, 2 * HOUR_US, WIDTH) });
  });
});

describe('the zoom slider and the track in step', () => {
  it.each([
    ['the shortest span', SPAN_MIN_US, SLIDER_STEPS],
    ['the longest span', SPAN_MAX_US, 0],
  ] as const)('%s sits at the slider’s end: the closest view on the right, beside Zoom in', (_, span, value) => {
    expect(sliderValue(span)).toBe(value);
    expect(sliderSpanUs(value)).toBe(span);
  });

  it('every slider step gives a span that gives the same step back', () => {
    for (let value = 0; value <= SLIDER_STEPS; value += 1) expect(sliderValue(sliderSpanUs(value))).toBe(value);
  });

  it('is logarithmic: the middle is the geometric mean of the ends', () => {
    expect(sliderSpanUs(SLIDER_STEPS / 2)).toBeCloseTo(Math.sqrt(SPAN_MIN_US * SPAN_MAX_US), -3);
  });

  it('a span from − or + or the wheel moves the slider, and the slider’s span is the track’s', () => {
    let t: DockTimeline = startTimeline(NOW, WIDTH);
    t = zoomed(t, zoomInSpanUs(t.view.spanUs), NOW);
    expect(t.view.spanUs).toBe(zoomInSpanUs(DEFAULT_SPAN_US));
    // + moves the slider right, toward the + button, and − moves it left.
    expect(sliderValue(t.view.spanUs)).toBeGreaterThan(sliderValue(DEFAULT_SPAN_US));
    t = zoomed(t, sliderSpanUs(700), NOW);
    expect(sliderValue(t.view.spanUs)).toBe(700);
    t = zoomed(t, zoomOutSpanUs(t.view.spanUs), NOW);
    expect(sliderValue(t.view.spanUs)).toBeLessThan(700);
  });

  it.each([
    ['a span under the shortest', 60 * SEC_US, SPAN_MIN_US],
    ['a span over the longest', 3 * 24 * HOUR_US, SPAN_MAX_US],
  ] as const)('%s is held to the range', (_, span, expected) => {
    expect(zoomed(startTimeline(NOW, WIDTH), span, NOW).view.spanUs).toBe(expected);
  });

  it('zooming live keeps the playhead on now; away, on the release time', () => {
    const live = zoomed(startTimeline(NOW, WIDTH), 4 * HOUR_US, NOW + SEC_US);
    expect(live).toEqual({ live: true, view: liveView(NOW + SEC_US, 4 * HOUR_US, WIDTH) });
    const away = released(live, { kind: 'commit', timeUs: NOW - 5 * HOUR_US }, NOW);
    const z = zoomed(away, 30 * MIN_US, NOW);
    expect(z.live).toBe(false);
    expect(z.view.playheadUs).toBe(NOW - 5 * HOUR_US);
    expect(z.view.spanUs).toBe(30 * MIN_US);
  });

  it('the span menu offers six spans, each with a label of its own to tick', () => {
    expect(SPAN_PRESETS_US.map(formatSpanLabel)).toEqual(['5 min', '15 min', '1 h', '4 h', '12 h', '24 h']);
    expect(SPAN_PRESETS_US).toEqual([5 * MIN_US, 15 * MIN_US, HOUR_US, 4 * HOUR_US, 12 * HOUR_US, 24 * HOUR_US]);
  });
});

describe('what the status says', () => {
  const at = (over: Partial<Parameters<typeof dockStatus>[0]>) =>
    dockStatus({ live: true, scrubUs: null, playheadUs: NOW, nowUs: NOW, timeZone: 'UTC', ...over });
  it.each([
    ['live: now, muted', at({}), { time: '15:30:45', day: 'Today', tone: 'live' }],
    ['live in New York', at({ timeZone: 'America/New_York' }), { time: '10:30:45', day: 'Today', tone: 'live' }],
    ['let go 20 min back: that time in blue', at({ live: false, playheadUs: NOW - 20 * MIN_US }), { time: '15:10:45', day: 'Today', tone: 'recorded' }],
    ['let go yesterday', at({ live: false, playheadUs: NOW - 24 * HOUR_US }), { time: '15:30:45', day: 'Yesterday', tone: 'recorded' }],
    ['let go last Friday', at({ live: false, playheadUs: NOW - 3 * 24 * HOUR_US }), { time: '15:30:45', day: 'Fri 11 Dec', tone: 'recorded' }],
    ['scrubbing from live: the scrub time, in blue', at({ scrubUs: NOW - HOUR_US }), { time: '14:30:45', day: 'Today', tone: 'recorded' }],
    ['scrubbing away: the scrub time', at({ live: false, playheadUs: NOW - 5 * HOUR_US, scrubUs: NOW - 2 * HOUR_US }), { time: '13:30:45', day: 'Today', tone: 'recorded' }],
  ] as const)('%s', (_, status, expected) => {
    expect(status).toEqual(expected);
  });
});

describe('the overlay’s state chip', () => {
  const liveChip = { chip: 'Live', tone: 'live' as const, pulse: true };
  it.each([
    ['live: the camera’s state', null, { text: 'Live', tone: 'live', pulse: true }],
    ['let go today: the time, in blue', { timeUs: NOW - 30 * MIN_US, nowUs: NOW, timeZone: 'UTC' }, { text: '15:00:45', tone: 'recorded', pulse: false, recorded: { day: null, time: '15:00:45', spoken: 'Recorded 15:00:45' } }],
    ['let go yesterday: the day first', { timeUs: NOW - 24 * HOUR_US, nowUs: NOW, timeZone: 'UTC' }, { text: 'Yesterday 15:30:45', tone: 'recorded', pulse: false, recorded: { day: 'Yesterday', time: '15:30:45', spoken: 'Recorded yesterday 15:30:45' } }],
    ['let go last Friday', { timeUs: NOW - 3 * 24 * HOUR_US, nowUs: NOW, timeZone: 'UTC' }, { text: 'Fri 11 Dec 15:30:45', tone: 'recorded', pulse: false, recorded: { day: 'Fri 11 Dec', time: '15:30:45', spoken: 'Recorded Fri 11 Dec 15:30:45' } }],
  ] as const)('%s', (_, recorded, expected) => {
    expect(overlayChip(liveChip, recorded)).toEqual(expected);
  });

  it('keeps the camera’s own state while live, whatever it is', () => {
    expect(overlayChip({ chip: 'Offline', tone: 'bad', pulse: false }, null)).toEqual({ text: 'Offline', tone: 'bad', pulse: false });
  });
});

describe('what the screen knows of a camera’s recordings', () => {
  const footage: Footage = { main: { earliest_us: NOW - HOUR_US, rewrites: 0, recording_since_us: NOW - HOUR_US }, sub: null };
  const entries = new Map([['garage', footage], ['empty', { main: null, sub: null }]]);
  it.each([
    ['the server does not publish footage', false, entries, 'garage', 'unknown'],
    ['no snapshot yet', true, null, 'garage', 'unknown'],
    ['an entry', true, entries, 'garage', 'entry'],
    ['no entry', true, entries, 'porch', 'none'],
    ['an entry with neither stream', true, entries, 'empty', 'none'],
  ] as const)('%s: %s', (_, mirror, map, id, kind) => {
    expect(recordingOf(mirror, map, id).kind).toBe(kind);
  });
});

describe('the dock’s line', () => {
  const recording = (earliestAgo: number, recordingNow = true) => ({
    kind: 'entry' as const,
    footage: { main: { earliest_us: NOW - earliestAgo, rewrites: 0, recording_since_us: recordingNow ? NOW - earliestAgo : null }, sub: null },
  });
  const input = (over: Partial<DockNoteInput>): DockNoteInput => ({
    recording: recording(5 * HOUR_US),
    streamLive: true,
    status: { kind: 'idle' },
    failedDays: new Set(),
    nowUs: NOW,
    timeZone: 'UTC',
    ...over,
  });
  it.each([
    ['recording for hours: nothing', input({}), null],
    ['not known yet: nothing', input({ recording: { kind: 'unknown' } }), null],
    ['no entry, live: recording is off', input({ recording: { kind: 'none' } }), { kind: 'recording-off', text: 'Recording is off for this camera · live only', action: null }],
    ['no entry, not live', input({ recording: { kind: 'none' }, streamLive: false }), { kind: 'nothing-recorded', text: 'Nothing recorded for this camera · live only', action: null }],
    ['no entry, health not in yet: nothing', input({ recording: { kind: 'none' }, streamLive: null }), null],
    ['recording since 2 min ago', input({ recording: recording(2 * MIN_US + 30 * SEC_US) }), { kind: 'just-started', text: 'Recording started 2 min ago', action: null }],
    ['recording since 20 s ago', input({ recording: recording(20 * SEC_US) }), { kind: 'just-started', text: 'Recording started just now', action: null }],
    ['recording since just under 10 min', input({ recording: recording(JUST_STARTED_US - 1) }), { kind: 'just-started', text: 'Recording started 9 min ago', action: null }],
    ['recording since 10 min: nothing', input({ recording: recording(JUST_STARTED_US) }), null],
    ['recent footage, but not recording now: nothing', input({ recording: recording(MIN_US, false) }), null],
    ['one day refused', input({ failedDays: new Set(['2026-12-13']) }), { kind: 'failed-days', text: 'The server refused the recordings for Yesterday.', action: 'reload-days' }],
    ['today refused', input({ failedDays: new Set(['2026-12-14']) }), { kind: 'failed-days', text: 'The server refused the recordings for Today.', action: 'reload-days' }],
    ['three days refused', input({ failedDays: new Set(['2026-12-12', '2026-12-13', '2026-12-14']) }), { kind: 'failed-days', text: 'The server refused the recordings for 3 days.', action: 'reload-days' }],
    ['stopped, not found', input({ status: { kind: 'stopped', reason: 'not_found' } }), { kind: 'not-found', text: 'The server has no recordings of this camera for this device.', action: 'retry' }],
    ['stopped, signed out', input({ status: { kind: 'stopped', reason: 'unauthenticated' } }), { kind: 'signed-out', text: 'Sign in again to see the recordings.', action: null }],
    ['stopped comes before refused days', input({ status: { kind: 'stopped', reason: 'not_found' }, failedDays: new Set(['2026-12-13']) }), { kind: 'not-found', text: 'The server has no recordings of this camera for this device.', action: 'retry' }],
    ['refused days come before recording off', input({ recording: { kind: 'none' }, failedDays: new Set(['2026-12-13']) }), { kind: 'failed-days', text: 'The server refused the recordings for Yesterday.', action: 'reload-days' }],
  ] as const)('%s', (_, given, expected) => {
    expect(dockNote(given)).toEqual(expected);
  });

  it('labels a refused day in the server’s zone', () => {
    // 01:00 UTC on the 14th is still the 13th in New York: that day is today there.
    const early = Date.UTC(2026, 11, 14, 1) * 1_000;
    expect(dockNote(input({ failedDays: new Set(['2026-12-13']), nowUs: early, timeZone: 'America/New_York' }))?.text).toBe('The server refused the recordings for Today.');
  });
});

describe('how often now moves', () => {
  it.each([
    ['an hour across 1000 px at 2×: half a device pixel is 900 ms, but a second’s edge comes first', HOUR_US, 1_000, 2, 500, 501],
    ['an hour across 1000 px at 2×, on a second’s edge', HOUR_US, 1_000, 2, 0, 900],
    ['5 min across 1000 px at 2×: 75 ms', 5 * MIN_US, 1_000, 2, 0, 75],
    ['5 min across 4000 px at 3×: never sooner than a frame', 5 * MIN_US, 4_000, 3, 0, NOW_TICK_MIN_MS],
    ['24 h across 300 px: at least each second', 24 * HOUR_US, 300, 1, 0, NOW_TICK_MAX_MS],
    ['24 h, half a second in', 24 * HOUR_US, 300, 1, 500, 501],
    ['not measured yet: a tenth of a second', HOUR_US, 0, 2, 0, 100],
    ['no pixel ratio counts as 1', HOUR_US, 1_000, 0, 0, NOW_TICK_MAX_MS],
  ] as const)('%s', (_, span, width, dpr, nowMs, expected) => {
    expect(nowTickDelayMs(span, width, dpr, nowMs)).toBe(expected);
  });
});

describe('opening an event, and the Go live count', () => {
  const base = startTimeline(NOW, WIDTH, 5 * MIN_US);

  it('fits a short event at the closest view whatever the span was, with the playhead at exact startUs', () => {
    const wide = startTimeline(NOW, WIDTH, 24 * HOUR_US);
    expect(pickedEventView(wide, { startUs: NOW - HOUR_US, endUs: NOW - HOUR_US + 60 * SEC_US }, NOW).view.spanUs).toBe(SPAN_MIN_US);
    // The playhead sits at 75 % of the track, so 75 s of a 5-minute view lie to its right; less a 5 % margin, 60 s fit.
    const startUs = NOW - 10 * MIN_US;
    const picked = pickedEventView(base, { startUs, endUs: startUs + 60 * SEC_US }, NOW);
    expect(picked.live).toBe(false);
    expect(picked.view.playheadUs).toBe(startUs);
    expect(picked.view.spanUs).toBe(5 * MIN_US);
  });

  it('widens the view so the whole event lies right of the playhead when it does not fit there, capped at 24 h', () => {
    const startUs = NOW - 20 * MIN_US;
    const ninety = pickedEventView(base, { startUs, endUs: startUs + 90 * SEC_US }, NOW);
    expect(ninety.view.playheadUs).toBe(startUs);
    expect(ninety.view.spanUs).toBe(450 * SEC_US);
    expect(ninety.view.endUs).toBeGreaterThan(startUs + 90 * SEC_US);

    const longEvent = pickedEventView(base, { startUs, endUs: startUs + 8 * MIN_US }, NOW);
    expect(longEvent.view.playheadUs).toBe(startUs);
    expect(longEvent.view.spanUs).toBe(40 * MIN_US);

    const hugeEvent = pickedEventView(base, { startUs: NOW - 16 * HOUR_US, endUs: NOW - HOUR_US }, NOW);
    expect(hugeEvent.view.spanUs).toBe(SPAN_MAX_US);
  });

  it('uses nowUs for an active event that does not fit', () => {
    const active = pickedEventView(base, { startUs: NOW - 7 * MIN_US, endUs: null, active: true }, NOW);
    expect(active.live).toBe(false);
    expect(active.view.playheadUs).toBe(NOW - 7 * MIN_US);
    expect(active.view.spanUs).toBe(35 * MIN_US);
  });

  it('fits a grouped row: a 122-second group in a five-minute view is visible whole', () => {
    const rowStartUs = NOW - 30 * MIN_US;
    const rowEndUs = rowStartUs + 122 * SEC_US;
    // Opened at its first clip: the playhead at the row's start, the row's end inside the right edge.
    const first = pickedEventView(base, { startUs: rowStartUs, endUs: rowEndUs, rowStartUs }, NOW);
    expect(first.view.playheadUs).toBe(rowStartUs);
    expect(first.view.startUs).toBeLessThanOrEqual(rowStartUs);
    expect(first.view.endUs).toBeGreaterThan(rowEndUs);
    expect(first.view.spanUs).toBe(610 * SEC_US);
    // Opened at a later clip (a notification for it): the playhead there, the earlier clips to its left, all inside.
    const laterStartUs = rowStartUs + 100 * SEC_US;
    const later = pickedEventView(base, { startUs: laterStartUs, endUs: rowEndUs, rowStartUs }, NOW);
    expect(later.view.playheadUs).toBe(laterStartUs);
    expect(later.view.startUs).toBeLessThan(rowStartUs);
    expect(later.view.endUs).toBeGreaterThan(rowEndUs);
    expect(later.view.spanUs).toBe(5 * MIN_US);
    // A later clip far into a long row: the left side decides.
    const deep = pickedEventView(base, { startUs: rowStartUs + 280 * SEC_US, endUs: rowStartUs + 290 * SEC_US, rowStartUs }, NOW);
    expect(deep.view.startUs).toBeLessThan(rowStartUs);
    expect(deep.view.spanUs).toBe(400 * SEC_US);
  });

  it('starts from oldestUs when an event begins before oldest footage but runs into kept footage, and stays before-oldest when it ends before oldest', () => {
    const oldest = NOW - 10 * MIN_US;
    const straddling = { startUs: oldest - 5 * SEC_US, endUs: oldest + 10 * SEC_US };
    expect(pickedEventStartUs(straddling, oldest)).toBe(oldest);
    expect(pickedEventView(base, straddling, NOW, oldest).view.playheadUs).toBe(oldest);

    const activeStraddling = { startUs: oldest - 5 * SEC_US, endUs: null, active: true };
    expect(pickedEventStartUs(activeStraddling, oldest)).toBe(oldest);

    const fullyBefore = { startUs: oldest - 20 * SEC_US, endUs: oldest - 2 * SEC_US };
    expect(pickedEventStartUs(fullyBefore, oldest)).toBe(fullyBefore.startUs);
    expect(pickedEventView(base, fullyBefore, NOW, oldest).view.playheadUs).toBe(fullyBefore.startUs);
  });

  it('changes dockMenuLayoutKey when phone portrait toggles or ⋯ moves between rows', () => {
    const phoneNarrow = dockMenuLayoutKey(true, 'narrow');
    const tabletNarrow = dockMenuLayoutKey(false, 'narrow');
    const wide = dockMenuLayoutKey(false, 'wide');
    const overlay = dockMenuLayoutKey(false, 'overlay');
    // Phone portrait -> narrow non-phone moves ⋯ from actions to zoom and drops span button.
    expect(phoneNarrow).not.toBe(tabletNarrow);
    // Narrow non-phone -> wide moves ⋯ from zoom back to actions.
    expect(tabletNarrow).not.toBe(wide);
    // Wide -> overlay keeps ⋯ in actions and phonePortrait false.
    expect(wide).toBe(overlay);
  });
});
