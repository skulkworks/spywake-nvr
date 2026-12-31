import { describe, expect, it } from 'vitest';
import { prepareCoverage, type StreamCoverageInput } from '../src/ui/timeline/coverage';
import { localMidnightUs } from '../src/ui/timeline/timezone';
import {
  buildTrackScene,
  describeTrack,
  NOTHING_RECORDED_LABEL,
  sceneHasVisibleActive,
  sceneHasVisibleLoading,
  sceneWithHover,
} from '../src/ui/timeline/track-scene';
import type { TimelineEvent } from '../src/ui/timeline/events';
import type { PointerKind } from '../src/ui/timeline/sizes';
import { HOUR_US, MIN_US, SEC_US } from '../src/ui/timeline/units';
import { createTimelineView, timeToX, type TrackModel } from '../src/ui/timeline/view';

const UTC = 'UTC';
const us = (iso: string): number => Date.parse(iso) * 1_000;
const run = (a: string, b: string) => ({ start_us: us(a), end_us: us(b), recorded_us: us(b) - us(a) });
const mouse = { head: 16, well: 36, knob: 12 };
const touch = { head: 16, well: 52, knob: 16 };

const NOW = us('2026-12-13T14:30:00Z');
const today = new Set(['2026-12-13']);
const both = new Set(['2026-12-12', '2026-12-13']);

/** Main from 00:00 with a 2h 14m gap 08:00–10:14, a 4 min gap 12:01–12:05, and sub alone 13:00–13:20. */
const dayItems: StreamCoverageInput[] = [
  {
    stream: 'main',
    earliest_us: us('2026-12-01T00:00:00Z'),
    runs: [
      run('2026-12-12T00:00:00Z', '2026-12-13T08:00:00Z'),
      run('2026-12-13T10:14:00Z', '2026-12-13T12:01:00Z'),
      run('2026-12-13T12:05:00Z', '2026-12-13T13:00:00Z'),
      run('2026-12-13T13:20:00Z', '2026-12-13T14:30:00Z'),
    ],
  },
  {
    stream: 'sub',
    earliest_us: us('2026-12-01T00:00:00Z'),
    runs: [
      run('2026-12-12T00:00:00Z', '2026-12-13T08:00:00Z'),
      run('2026-12-13T10:14:00Z', '2026-12-13T12:01:00Z'),
      run('2026-12-13T12:05:00Z', '2026-12-13T14:30:00Z'),
    ],
  },
];

function scene(opts: {
  playheadUs: number;
  spanUs: number;
  widthPx?: number;
  model?: TrackModel;
  live?: boolean;
  items?: StreamCoverageInput[];
  loaded?: ReadonlySet<string>;
  nowUs?: number;
  timeZone?: string;
  sizes?: typeof mouse;
}) {
  const nowUs = opts.nowUs ?? NOW;
  const timeZone = opts.timeZone ?? UTC;
  const loadedDays = opts.loaded ?? both;
  const view = createTimelineView({
    playheadUs: opts.playheadUs,
    spanUs: opts.spanUs,
    widthPx: opts.widthPx ?? 1440,
    model: opts.model,
    live: opts.live,
  });
  const prepared = prepareCoverage({ items: opts.items ?? dayItems, nowUs, loadedDays, timeZone });
  return {
    view,
    prepared,
    scene: buildTrackScene({ view, prepared, loadedDays, timeZone, live: opts.live ?? false, sizes: opts.sizes ?? mouse }),
  };
}

describe('buildTrackScene', () => {
  it('places the well under the head at mouse and touch sizes', () => {
    expect(scene({ playheadUs: NOW, spanUs: HOUR_US }).scene).toMatchObject({ wellTop: 16, wellHeight: 36, widthPx: 1440 });
    expect(scene({ playheadUs: NOW, spanUs: HOUR_US, sizes: touch }).scene).toMatchObject({ wellTop: 16, wellHeight: 52 });
  });

  it('draws footage, a labelled wide gap and an unlabelled narrow gap from the model (12 h around 11:00)', () => {
    const { view, scene: s } = scene({ playheadUs: us('2026-12-13T11:00:00Z'), spanUs: 12 * HOUR_US });
    const x = (iso: string) => timeToX(view, us(iso));
    expect(s.gaps.map((g) => [g.label, g.x1, g.x2])).toEqual([
      ['No recording · 2h 14m', x('2026-12-13T08:00:00Z'), x('2026-12-13T10:14:00Z')],
      [null, x('2026-12-13T12:01:00Z'), x('2026-12-13T12:05:00Z')],
    ]);
    expect(s.gaps[0].labelX).toBeCloseTo((x('2026-12-13T08:00:00Z') + x('2026-12-13T10:14:00Z')) / 2, 9);
    expect(s.subOnly).toEqual([{ x1: x('2026-12-13T13:00:00Z'), x2: x('2026-12-13T13:20:00Z') }]);
    expect(s.recorded.length).toBe(4);
    expect(s.beforeOldest).toBeNull();
    // The view runs 02:00 to 14:00, before now.
    expect(s.future).toBeNull();
    expect(s.loading).toEqual([]);
    expect(s.nothingRecorded).toBeNull();
  });

  it('starts a gap clipped by the view at its true start, so the dashes move with time', () => {
    const { view, scene: s } = scene({ playheadUs: us('2026-12-13T10:00:00Z'), spanUs: HOUR_US });
    expect(s.gaps).toHaveLength(1);
    expect(s.gaps[0].x1).toBe(0);
    expect(s.gaps[0].dashOriginX).toBeCloseTo(timeToX(view, us('2026-12-13T08:00:00Z')), 9);
    expect(s.gaps[0].dashOriginX).toBeLessThan(0);
    // The label is centred on the visible part of the gap.
    expect(s.gaps[0].labelX).toBeCloseTo(s.gaps[0].x2 / 2, 9);
  });

  it('hatches a day still loading, labels it, and draws no gap or footage there (view across midnight)', () => {
    const now = us('2026-12-13T00:40:00Z');
    const { view, scene: s } = scene({ playheadUs: now, spanUs: 2 * HOUR_US, live: true, nowUs: now, loaded: today });
    const midnight = localMidnightUs({ year: 2026, month: 12, day: 13 }, UTC);
    expect(s.loading).toEqual([{ x1: 0, x2: timeToX(view, midnight), label: 'Loading yesterday…', labelX: timeToX(view, midnight) / 2 }]);
    expect(s.gaps).toEqual([]);
    expect(s.recorded.every((r) => r.x1 >= timeToX(view, midnight) - 1e-9)).toBe(true);
    expect(s.midnights).toEqual([timeToX(view, midnight)]);
    expect(s.ticks.find((t) => t.midnight)?.label).toBe('Sun 13');
    expect(sceneHasVisibleLoading(s)).toBe(true);
  });

  it('darkens the well before the oldest footage', () => {
    const items: StreamCoverageInput[] = [
      { stream: 'main', earliest_us: us('2026-12-13T09:00:00Z'), runs: [run('2026-12-13T09:00:00Z', '2026-12-13T14:30:00Z')] },
    ];
    const { view, scene: s } = scene({ playheadUs: us('2026-12-13T09:30:00Z'), spanUs: 2 * HOUR_US, items });
    expect(s.beforeOldest).toEqual({ x1: 0, x2: timeToX(view, us('2026-12-13T09:00:00Z')) });
    expect(s.gaps).toEqual([]);
    expect(s.loading).toEqual([]);
  });

  it('says a camera with nothing recorded has nothing recorded, over the past part of the well only', () => {
    const { view, scene: s } = scene({ playheadUs: NOW, spanUs: HOUR_US, items: [{ stream: 'main', runs: [] }], live: true });
    expect(s.nothingRecorded).toEqual({ x1: 0, x2: timeToX(view, NOW), label: NOTHING_RECORDED_LABEL, labelX: timeToX(view, NOW) / 2 });
    expect(s).toMatchObject({ recorded: [], subOnly: [], gaps: [], loading: [], beforeOldest: null });
    expect(s.future?.x1).toBeCloseTo(1080, 9);
  });

  it('drops the nothing-recorded label when the past part is narrower than a gap label', () => {
    const { scene: s } = scene({ playheadUs: NOW, spanUs: HOUR_US, widthPx: 140, items: [{ stream: 'main', runs: [] }], live: true });
    expect(s.nothingRecorded?.label).toBeNull();
  });

  it.each([
    { model: 'fixed' as const, live: true, x: 1080 },
    { model: 'fixed' as const, live: false, x: 1080 },
    { model: 'moving' as const, live: true, x: 1440 * 0.96 },
    { model: 'moving' as const, live: false, x: 1080 },
  ])('puts the playhead where the model says in the $model model (live $live)', ({ model, live, x }) => {
    const { scene: s } = scene({ playheadUs: NOW, spanUs: HOUR_US, model, live });
    expect(s.playhead?.x).toBeCloseTo(x, 6);
    expect(s.playhead?.live).toBe(live);
  });

  it.each([
    { name: 'just inside the knob', offsetPx: 11, shown: true },
    { name: 'past the knob', offsetPx: 13, shown: false },
  ])('keeps a moving-model playhead off the right end $name', ({ offsetPx, shown }) => {
    const view = createTimelineView({ playheadUs: NOW, spanUs: HOUR_US, widthPx: 1440, model: 'moving', viewEndUs: NOW - (offsetPx * HOUR_US) / 1440 });
    const prepared = prepareCoverage({ items: dayItems, nowUs: NOW, loadedDays: both, timeZone: UTC });
    const s = buildTrackScene({ view, prepared, loadedDays: both, timeZone: UTC, live: false, sizes: mouse });
    expect(s.playhead !== null).toBe(shown);
  });

  it.each([
    { name: '23 h day', day: 8, month: 3 },
    { name: '25 h day', day: 1, month: 11 },
  ])('puts midnight lines on local midnight in America/Boise on the $name', ({ day, month }) => {
    const tz = 'America/Boise';
    const start = localMidnightUs({ year: 2026, month, day }, tz);
    const end = localMidnightUs({ year: 2026, month, day: day + 1 }, tz);
    const now = end + 6 * HOUR_US;
    const items: StreamCoverageInput[] = [{ stream: 'main', earliest_us: start - 48 * HOUR_US, runs: [{ start_us: start - 48 * HOUR_US, end_us: now, recorded_us: now - start + 48 * HOUR_US }] }];
    const loaded = new Set([`2026-${String(month).padStart(2, '0')}-${String(day).padStart(2, '0')}`]);
    // A view from 30 min before the day to 30 min after it.
    const spanUs = Math.min(24 * HOUR_US, end - start + HOUR_US);
    const view = createTimelineView({ playheadUs: start - 30 * MIN_US + 0.75 * spanUs, spanUs, widthPx: 1440 });
    const prepared = prepareCoverage({ items, nowUs: now, loadedDays: loaded, timeZone: tz });
    const s = buildTrackScene({ view, prepared, loadedDays: loaded, timeZone: tz, live: false, sizes: mouse });
    const expected = [start, end].filter((t) => t >= view.startUs && t <= view.endUs).map((t) => timeToX(view, t));
    expect(expected.length).toBeGreaterThan(0);
    expect(s.midnights).toEqual(expected);
  });

  it('gives the start of a gap that runs up to now, whose label grows with now, and null when there is none', () => {
    // Main stops at 13:00 and nothing has been recorded since: the gap 13:00–14:30 runs up to now.
    const stopped: StreamCoverageInput[] = [{ ...dayItems[0], runs: dayItems[0].runs.slice(0, 3) }];
    const s = scene({ playheadUs: us('2026-12-13T12:30:00Z'), spanUs: 12 * HOUR_US, items: stopped, loaded: today });
    expect(s.scene.nowGapStartUs).toBe(us('2026-12-13T13:00:00Z'));
    // Footage up to now: no such gap.
    expect(scene({ playheadUs: us('2026-12-13T12:30:00Z'), spanUs: 12 * HOUR_US }).scene.nowGapStartUs).toBeNull();
    // A view that ends before the gap starts does not show it.
    expect(scene({ playheadUs: us('2026-12-13T09:00:00Z'), spanUs: HOUR_US, items: stopped, loaded: today }).scene.nowGapStartUs).toBeNull();
    // On a 90 px track the gap is too narrow for its label, so its length is not on the picture.
    expect(scene({ playheadUs: us('2026-12-13T12:30:00Z'), spanUs: 12 * HOUR_US, widthPx: 90, items: stopped, loaded: today }).scene.nowGapStartUs).toBeNull();
  });

  it('keeps every drawn stretch inside the track on a busy day at 24 h', () => {
    const runs = [];
    const day0 = us('2026-12-13T00:00:00Z');
    for (let i = 0; i < 300; i++) {
      const a = day0 + i * 2.9 * MIN_US;
      runs.push({ start_us: a, end_us: a + 40_000_000, recorded_us: 40_000_000 });
    }
    const { scene: s } = scene({ playheadUs: NOW, spanUs: 24 * HOUR_US, items: [{ stream: 'main', earliest_us: day0, runs }], loaded: today });
    const all = [...s.recorded, ...s.subOnly, ...s.gaps, ...s.loading];
    expect(s.recorded.length).toBeGreaterThan(250);
    for (const r of all) {
      expect(r.x1).toBeGreaterThanOrEqual(0);
      expect(r.x2).toBeLessThanOrEqual(1440 + 1e-9);
      expect(r.x2).toBeGreaterThan(r.x1);
    }
  });
});

describe('describeTrack', () => {
  it.each([
    {
      name: 'live, on footage',
      playheadUs: NOW,
      live: true,
      text: 'Showing 13:45 to 14:45 today. Playhead at 14:30, live: recorded footage there.',
    },
    {
      name: 'in a gap',
      playheadUs: us('2026-12-13T09:00:00Z'),
      live: false,
      text: 'Showing 08:15 to 09:15 today. Playhead at 09:00: no recording there.',
    },
    {
      name: 'on sub stream only',
      playheadUs: us('2026-12-13T13:10:00Z'),
      live: false,
      text: 'Showing 12:25 to 13:25 today. Playhead at 13:10: only the sub stream recorded there.',
    },
    {
      name: 'across midnight',
      playheadUs: us('2026-12-13T00:30:00Z'),
      live: false,
      text: 'Showing yesterday 23:45 to today 00:45. Playhead at 00:30: recorded footage there.',
    },
    {
      name: 'today into tomorrow',
      playheadUs: us('2026-12-13T23:45:00Z'),
      spanUs: 2 * HOUR_US,
      live: false,
      text: 'Showing today 22:15 to Mon 14 Dec 00:15. Playhead at 23:45: in the future.',
    },
    {
      name: 'across midnight between two days before yesterday',
      playheadUs: us('2026-12-11T00:10:00Z'),
      live: false,
      text: 'Showing Thu 10 Dec 23:25 to Fri 11 Dec 00:25. Playhead at 00:10: footage there still loading.',
    },
    {
      name: 'within today',
      playheadUs: us('2026-12-13T11:45:00Z'),
      live: false,
      text: 'Showing 11:00 to 12:00 today. Playhead at 11:45: recorded footage there.',
    },
    {
      name: 'within a day before yesterday',
      playheadUs: us('2026-12-10T11:45:00Z'),
      live: false,
      text: 'Showing 11:00 to 12:00 on Thu 10 Dec. Playhead at 11:45: footage there still loading.',
    },
    {
      name: 'before the oldest footage',
      playheadUs: us('2026-11-20T12:00:00Z'),
      live: false,
      text: 'Showing 11:15 to 12:15 on Fri 20 Nov. Playhead at 12:00: before the oldest footage.',
    },
  ])('$name', ({ playheadUs, spanUs = HOUR_US, live, text }) => {
    const { view, prepared } = scene({ playheadUs, spanUs, live });
    expect(describeTrack(view, prepared, UTC, live)).toBe(text);
  });

  it('says when yesterday is still loading', () => {
    const { view, prepared } = scene({ playheadUs: us('2026-12-12T23:00:00Z'), spanUs: HOUR_US, loaded: today });
    expect(describeTrack(view, prepared, UTC, false)).toBe(
      'Showing 22:15 to 23:15 yesterday. Playhead at 23:00: footage there still loading.',
    );
  });

  it('says when nothing is recorded', () => {
    const { view, prepared } = scene({ playheadUs: NOW, spanUs: HOUR_US, items: [{ stream: 'main', runs: [] }] });
    expect(describeTrack(view, prepared, UTC, true)).toBe(
      'Showing 13:45 to 14:45 today. Playhead at 14:30, live: nothing recorded on this camera.',
    );
  });
});

describe('the knob state in the scene', () => {
  it('carries the knob state to the playhead, at rest when not given', () => {
    const view = createTimelineView({ playheadUs: NOW, spanUs: HOUR_US, widthPx: 1440 });
    const prepared = prepareCoverage({ items: dayItems, nowUs: NOW, loadedDays: both, timeZone: UTC });
    const base = { view, prepared, loadedDays: both, timeZone: UTC, live: false, sizes: mouse };
    expect(buildTrackScene(base).playhead?.knob).toBe('rest');
    expect(buildTrackScene({ ...base, knob: 'pressed' }).playhead?.knob).toBe('pressed');
    expect(buildTrackScene({ ...base, knob: 'snapped' }).playhead?.knob).toBe('snapped');
  });
});

describe('marks, cluster pills, motion ticks, selected bracket and active events in the scene', () => {
  const ev = (
    id: string,
    startIso: string,
    durationSec: number,
    classes: TimelineEvent['classes'],
    active = false,
  ): TimelineEvent => ({
    id,
    startUs: us(startIso),
    endUs: us(startIso) + durationSec * SEC_US,
    classes,
    active,
  });

  const layoutCases: Array<{
    name: string;
    pointer: PointerKind;
    widthPx: number;
    sizes: typeof mouse;
    markTop: number;
    markHeight: number;
    markMinW: number;
    clusterMinW: number;
  }> = [
    { name: 'desktop wide mouse', pointer: 'mouse', widthPx: 1024, sizes: mouse, markTop: 19, markHeight: 24, markMinW: 8, clusterMinW: 24 },
    { name: 'narrow mouse', pointer: 'mouse', widthPx: 640, sizes: mouse, markTop: 19, markHeight: 24, markMinW: 8, clusterMinW: 24 },
    { name: 'phone portrait touch', pointer: 'touch', widthPx: 390, sizes: touch, markTop: 21, markHeight: 36, markMinW: 10, clusterMinW: 28 },
    { name: 'phone landscape overlay touch', pointer: 'touch', widthPx: 700, sizes: touch, markTop: 21, markHeight: 36, markMinW: 10, clusterMinW: 28 },
  ];

  it.each(layoutCases)(
    'places marks, cluster pills and motion ticks with exact rectangles for $name',
    ({ pointer, widthPx, sizes, markTop, markHeight, markMinW, clusterMinW }) => {
      const view = createTimelineView({
        model: 'moving',
        playheadUs: us('2026-12-13T12:00:00Z'),
        spanUs: 2 * HOUR_US,
        widthPx,
        viewEndUs: us('2026-12-13T13:00:00Z'),
      });
      const prepared = prepareCoverage({ items: dayItems, nowUs: NOW, loadedDays: both, timeZone: UTC });
      const events: TimelineEvent[] = [
        ev('short-two', '2026-12-13T11:15:00Z', 10, ['animal', 'person']),
        ev('c1', '2026-12-13T12:00:00Z', 20, ['person']),
        ev('c2', '2026-12-13T12:00:30Z', 20, ['vehicle']),
        ev('c3', '2026-12-13T12:01:00Z', 20, ['animal']),
        ev('m1', '2026-12-13T12:40:00Z', 15, ['motion']),
      ];
      const s = buildTrackScene({
        view,
        prepared,
        loadedDays: both,
        timeZone: UTC,
        live: false,
        events,
        pointer,
        sizes,
      });

      expect(s.markTop).toBe(markTop);
      expect(s.markHeight).toBe(markHeight);
      expect(s.items).toHaveLength(2);
      expect(s.items[0].type).toBe('event');
      if (s.items[0].type === 'event') {
        expect(s.items[0].x1).toBeCloseTo(timeToX(view, us('2026-12-13T11:15:00Z')), 6);
        expect(s.items[0].x2 - s.items[0].x1).toBeCloseTo(markMinW, 6);
        // PRIMARY_CLASS_ORDER puts person first and animal second even when given ['animal', 'person']
        expect(s.items[0].primaryClass).toBe('person');
        expect(s.items[0].secondaryClass).toBe('animal');
      }
      expect(s.items[1].type).toBe('cluster');
      if (s.items[1].type === 'cluster') {
        expect(s.items[1].count).toBe(3);
        expect(s.items[1].x2 - s.items[1].x1).toBeGreaterThanOrEqual(clusterMinW);
        expect(s.items[1].segments.map((seg) => seg.cls)).toEqual(['person', 'vehicle', 'animal']);
      }
      expect(s.motionTicks).toHaveLength(1);
      expect(s.motionTicks[0].event.id).toBe('m1');
      expect(sceneHasVisibleActive(s)).toBe(false);
    },
  );

  it('builds the selected bracket in the head and grows an active event with now', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-12-13T14:25:00Z'),
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: us('2026-12-13T14:40:00Z'),
    });
    const activeEv = ev('live-ev', '2026-12-13T14:20:00Z', 5, ['person'], true);
    const now1 = us('2026-12-13T14:25:00Z');
    const now2 = us('2026-12-13T14:30:00Z');

    const p1 = prepareCoverage({ items: dayItems, nowUs: now1, loadedDays: both, timeZone: UTC });
    const p2 = prepareCoverage({ items: dayItems, nowUs: now2, loadedDays: both, timeZone: UTC });

    const s1 = buildTrackScene({
      view,
      prepared: p1,
      loadedDays: both,
      timeZone: UTC,
      live: true,
      events: [activeEv],
      selectedEventId: 'live-ev',
      sizes: mouse,
    });
    const s2 = buildTrackScene({
      view,
      prepared: p2,
      loadedDays: both,
      timeZone: UTC,
      live: true,
      events: [activeEv],
      selectedEventId: 'live-ev',
      sizes: mouse,
    });

    expect(sceneHasVisibleActive(s1)).toBe(true);
    expect(s1.items[0].x1).toBeCloseTo(timeToX(view, us('2026-12-13T14:20:00Z')), 6);
    expect(s1.items[0].x2).toBeCloseTo(timeToX(view, now1), 6);
    expect(s2.items[0].x2).toBeCloseTo(timeToX(view, now2), 6);
    expect(s2.items[0].x2).toBeGreaterThan(s1.items[0].x2);

    expect(s1.selectedBracket).toEqual({ x1: s1.items[0].x1, x2: s1.items[0].x2 });
    expect(s2.selectedBracket).toEqual({ x1: s2.items[0].x1, x2: s2.items[0].x2 });
  });

  it('sceneWithHover highlights a hovered mark without a hairline and returns the hairline on empty track', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-12-13T12:00:00Z'),
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: us('2026-12-13T12:30:00Z'),
    });
    const prepared = prepareCoverage({ items: dayItems, nowUs: NOW, loadedDays: both, timeZone: UTC });
    const mark = ev('ev1', '2026-12-13T12:00:00Z', 60, ['person']);
    const base = buildTrackScene({
      view,
      prepared,
      loadedDays: both,
      timeZone: UTC,
      live: false,
      events: [mark],
      sizes: mouse,
    });
    const markX = timeToX(view, us('2026-12-13T12:00:30Z'));
    const overMark = sceneWithHover(base, markX);
    expect(overMark.hoveredItemIndex).toBe(0);
    expect(overMark.hover).toBeNull();
    expect(overMark.items).toBe(base.items);

    const overEmpty = sceneWithHover(overMark, 10);
    expect(overEmpty.hoveredItemIndex).toBeNull();
    expect(overEmpty.hover).toEqual({ x: 10 });

    const cleared = sceneWithHover(overEmpty, null);
    expect(cleared.hoveredItemIndex).toBeNull();
    expect(cleared.hover).toBeNull();
  });

  it('precomputes itemDrawOrder once per scene and reuses it across hover moves on empty track', () => {
    const view = createTimelineView({
      model: 'moving',
      playheadUs: us('2026-12-13T12:00:00Z'),
      spanUs: HOUR_US,
      widthPx: 720,
      viewEndUs: us('2026-12-13T12:30:00Z'),
    });
    const prepared = prepareCoverage({ items: dayItems, nowUs: NOW, loadedDays: both, timeZone: UTC });
    const wide = ev('wide', '2026-12-13T11:50:00Z', 600, ['vehicle']);
    const narrow = ev('narrow', '2026-12-13T11:52:00Z', 60, ['person']);
    const selected = ev('sel', '2026-12-13T12:10:00Z', 300, ['animal']);
    const base = buildTrackScene({
      view,
      prepared,
      loadedDays: both,
      timeZone: UTC,
      live: false,
      events: [wide, narrow, selected],
      selectedEventId: 'sel',
      sizes: mouse,
    });

    // Order is wider first (wide=0), then narrower (narrow=1), then selected on top (sel=2)
    expect(base.itemDrawOrder).toEqual([0, 1, 2]);

    // Moving hover across empty track keeps the exact same itemDrawOrder array reference
    const h1 = sceneWithHover(base, 10);
    const h2 = sceneWithHover(h1, 20);
    expect(h1.itemDrawOrder).toBe(base.itemDrawOrder);
    expect(h2.itemDrawOrder).toBe(base.itemDrawOrder);

    // Hovering the wide mark lifts it above narrow (but still under selected)
    const wideOnlyX = timeToX(view, us('2026-12-13T11:58:00Z'));
    const overWide = sceneWithHover(h2, wideOnlyX);
    expect(overWide.hoveredItemIndex).toBe(0);
    expect(overWide.itemDrawOrder).toEqual([1, 0, 2]);
  });
});
