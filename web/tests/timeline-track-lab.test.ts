import { describe, expect, it } from 'vitest';
import {
  buildCoverageLayout,
  coverageAt,
  coverageAtTime,
  coverageInRange,
  prepareCoverage,
  prepareCoverageHistory,
} from '../src/ui/timeline/coverage';
import { loadingStretches } from '../src/ui/timeline/days';
import { timelineTicks } from '../src/ui/timeline/ticks';
import { DAY_US, HOUR_US, MIN_US } from '../src/ui/timeline/units';
import { playheadX } from '../src/ui/timeline/view';
import {
  DEFAULT_LAB_SETTINGS,
  formatLabHash,
  formatLabHashWith,
  LAB_CASES,
  labCase,
  labView,
  parseLabExtras,
  parseLabHash,
} from '../src/ui/timeline/lab/cases';

describe('lab address', () => {
  it.each([
    { hash: '#timeline-lab', settings: DEFAULT_LAB_SETTINGS },
    {
      hash: '#timeline-lab?case=busy&span=300&model=moving&pointer=touch&clock=running',
      settings: { caseId: 'busy', spanUs: 5 * MIN_US, model: 'moving', pointer: 'touch', clock: 'running', playheadAt: null },
    },
    {
      hash: '#timeline-lab?case=live&clock=fast',
      settings: { ...DEFAULT_LAB_SETTINGS, caseId: 'live', clock: 'fast' },
    },
    {
      hash: '#timeline-lab?case=normal&model=moving&at=1',
      settings: { ...DEFAULT_LAB_SETTINGS, model: 'moving', playheadAt: 1 },
    },
    {
      hash: '#timeline-lab?case=normal&model=moving&at=1.5',
      settings: { ...DEFAULT_LAB_SETTINGS, model: 'moving' },
    },
    {
      hash: '#timeline-lab?case=nope&span=-4&model=x&pointer=pen&clock=slow',
      settings: DEFAULT_LAB_SETTINGS,
    },
  ])('reads $hash', ({ hash, settings }) => {
    expect(parseLabHash(hash)).toEqual(settings);
  });

  it('writes back what it reads', () => {
    for (const c of LAB_CASES) {
      for (const spanUs of [null, HOUR_US, DAY_US]) {
        for (const clock of ['running', 'fast'] as const) {
          for (const playheadAt of [null, 0, 1, 0.25]) {
            const s = { caseId: c.id, spanUs, model: 'moving' as const, pointer: 'touch' as const, clock, playheadAt };
            expect(parseLabHash(formatLabHash(s))).toEqual(s);
          }
        }
      }
    }
    expect(formatLabHash(DEFAULT_LAB_SETTINGS)).toBe('#timeline-lab?case=normal');
  });

  it('falls back to the first case for an unknown one', () => {
    expect(labCase('unknown').id).toBe('normal');
  });
});

describe('lab cases', () => {
  const at = (id: string, widthPx = 1408) => {
    const c = labCase(id);
    const view = labView(c, { ...DEFAULT_LAB_SETTINGS, caseId: id }, widthPx, c.nowUs);
    const prepared = prepareCoverage({ ...c.coverage, nowUs: c.nowUs, loadedDays: c.loadedDays, timeZone: c.timeZone });
    return {
      c,
      view,
      layout: buildCoverageLayout(prepared, view),
      loading: loadingStretches(view, c.timeZone, c.nowUs, c.loadedDays, prepared.earliestUs),
      ticks: timelineTicks(view, c.timeZone),
    };
  };

  it('has unique ids and a title for each', () => {
    expect(new Set(LAB_CASES.map((c) => c.id)).size).toBe(LAB_CASES.length);
    for (const c of LAB_CASES) expect(c.title.length).toBeGreaterThan(5);
  });

  it('keeps live cases on now and the others in the past', () => {
    for (const c of LAB_CASES) {
      if (c.live) expect(c.playheadUs, c.id).toBe(c.nowUs);
      else expect(c.playheadUs, c.id).toBeLessThan(c.nowUs);
    }
  });

  it('shows a wide labelled gap and a narrow unlabelled one on the normal day', () => {
    const { layout } = at('normal');
    expect(layout.gaps.map((g) => [g.label, g.showLabel])).toEqual([
      ['No recording · 15m', true],
      ['No recording · 2m', false],
    ]);
    expect(layout.recorded.length).toBe(3);
  });

  it('shows the future and a growing run while recording', () => {
    const { layout, view } = at('live');
    expect(layout.future?.x1).toBeCloseTo(playheadX(view), 9);
    expect(layout.recorded.at(-1)?.x2).toBeCloseTo(playheadX(view), 9);
  });

  it('shows the gap since a recording stopped, with its length', () => {
    expect(at('stopped').layout.gaps.map((g) => g.label)).toEqual(['No recording · 19m']);
  });

  it('shows sub-only footage', () => {
    expect(at('sub-only').layout.subOnly.length).toBe(1);
  });

  it('shows yesterday loading across midnight, and the midnight line', () => {
    const { loading, ticks } = at('midnight');
    expect(loading.map((l) => l.label)).toEqual(['Loading yesterday…']);
    expect(ticks.filter((t) => t.isMidnight).map((t) => t.label)).toEqual(['Mon 14']);
  });

  it('shows the time before the oldest footage', () => {
    expect(at('before-oldest').layout.beforeOldest).not.toBeNull();
  });

  it('shows a camera with nothing recorded', () => {
    expect(at('nothing').layout.noFootage).toBe(true);
  });

  it.each([
    { id: 'dst-23h', labels: ['Sun 8', 'Mon 9'] },
    { id: 'dst-25h', labels: ['Mon 2'] },
  ])('puts local midnights on the track on $id', ({ id, labels }) => {
    const { ticks } = at(id);
    expect(ticks.filter((t) => t.isMidnight).map((t) => t.label)).toEqual(labels);
  });

  it('pauses 10 h back on footage, with now well off the picture', () => {
    const { layout, view } = at('paused-back');
    expect(labCase('paused-back').nowUs - view.endUs).toBeGreaterThan(9.9 * HOUR_US);
    expect(layout.recorded.length).toBe(1);
    expect(layout.gaps).toEqual([]);
    expect(layout.future).toBeNull();
  });

  it('makes the busy day busy, and the same every time', () => {
    const { layout } = at('busy');
    expect(layout.recorded.length).toBeGreaterThan(250);
    expect(layout.subOnly.length).toBeGreaterThan(10);
    expect(layout.gaps.length).toBeGreaterThan(250);
  });

  it('generates the busy day the same every time: pinned counts, first runs and totals', () => {
    const [main, sub] = labCase('busy').coverage.items;
    const summary = (runs: typeof main.runs) => ({
      count: runs.length,
      first: [runs[0].start_us, runs[0].end_us],
      secondStart: runs[1].start_us,
      lastEnd: runs[runs.length - 1].end_us,
      totalUs: runs.reduce((s, r) => s + (r.end_us - r.start_us), 0),
    });
    // 12 December 2026 00:00 in London is 1797033600000000 µs.
    expect(summary(main.runs)).toEqual({
      count: 756,
      first: [1797033600000000, 1797033643932739],
      secondStart: 1797033705507714,
      lastEnd: 1797204534214883,
      totalUs: 57638778204,
    });
    expect(summary(sub.runs)).toEqual({
      count: 833,
      first: [1797033600000000, 1797033643932739],
      secondStart: 1797033705507714,
      lastEnd: 1797204534214883,
      totalUs: 63855075588,
    });
  });

  it('shows an open gap from midnight with no length beside a closed gap of the same width with one', () => {
    const { layout } = at('open-gap');
    expect(layout.gaps.map((g) => [g.label, g.showLabel, Math.round(g.x2 - g.x1)])).toEqual([
      ['No recording', true, 235],
      ['No recording · 20m', true, 235],
    ]);
  });

  it('puts the moving playhead at either end of the track when asked', () => {
    const c = labCase('normal');
    for (const playheadAt of [0, 1]) {
      const view = labView(c, { ...DEFAULT_LAB_SETTINGS, model: 'moving', playheadAt }, 1408, c.nowUs);
      expect(playheadX(view)).toBeCloseTo(playheadAt * 1408, 6);
    }
    // The fixed model has no such setting.
    expect(playheadX(labView(c, { ...DEFAULT_LAB_SETTINGS, playheadAt: 0 }, 1408, c.nowUs))).toBeCloseTo(0.75 * 1408, 6);
  });
});

describe('lab cases from a coverage history', () => {
  it.each(LAB_CASES.map((c) => ({ id: c.id, c })))('$id: the same coverage and layout as prepareCoverage at several times of now', ({ c }) => {
    const input = { ...c.coverage, nowUs: c.nowUs, loadedDays: c.loadedDays, timeZone: c.timeZone };
    const history = prepareCoverageHistory(input);
    for (const nowUs of [c.nowUs, c.nowUs + 150_000, c.nowUs + MIN_US, c.nowUs + HOUR_US, c.nowUs + 10 * HOUR_US, c.nowUs + 3 * DAY_US]) {
      const whole = prepareCoverage({ ...input, nowUs });
      expect(coverageAt(history, nowUs)).toEqual(whole);
      for (const spanUs of [5 * MIN_US, HOUR_US, DAY_US]) {
        const view = labView(c, { ...DEFAULT_LAB_SETTINGS, caseId: c.id, spanUs }, 1408, nowUs);
        const inView = coverageInRange(history, nowUs, view.startUs, view.endUs);
        expect(buildCoverageLayout(inView, view)).toEqual(buildCoverageLayout(whole, view));
        expect(coverageAtTime(inView, view.playheadUs)).toEqual(coverageAtTime(whole, view.playheadUs));
      }
    }
  });
});

describe('lab extras', () => {
  it.each([
    { hash: '#timeline-lab', want: { gestures: true, tall: false, wide: false } },
    { hash: '#timeline-lab?case=busy&gestures=0', want: { gestures: false, tall: false, wide: false } },
    { hash: '#timeline-lab?case=busy&tall=1&gestures=1', want: { gestures: true, tall: true, wide: false } },
    { hash: '#timeline-lab?case=busy&wide=1', want: { gestures: true, tall: false, wide: true } },
  ])('reads $hash', ({ hash, want }) => {
    expect(parseLabExtras(hash)).toEqual(want);
  });

  it('writes the extras after the settings, which read the same', () => {
    const s = { ...DEFAULT_LAB_SETTINGS, caseId: 'live', model: 'moving' as const };
    const hash = formatLabHashWith(s, { gestures: false, tall: true, wide: true });
    expect(hash).toBe('#timeline-lab?case=live&model=moving&gestures=0&tall=1&wide=1');
    expect(parseLabHash(hash)).toEqual(s);
    expect(parseLabExtras(hash)).toEqual({ gestures: false, tall: true, wide: true });
    expect(formatLabHashWith(s, { gestures: true, tall: false, wide: false })).toBe(formatLabHash(s));
  });

  it('places a case live or not on request', () => {
    const c = labCase('normal');
    const later = c.nowUs + 5 * MIN_US;
    expect(labView(c, DEFAULT_LAB_SETTINGS, 1000, later)).toEqual(labView(c, DEFAULT_LAB_SETTINGS, 1000, later, false));
    expect(labView(c, DEFAULT_LAB_SETTINGS, 1000, later, true).playheadUs).toBe(later);
    const moving = { ...DEFAULT_LAB_SETTINGS, model: 'moving' as const };
    // Live in the moving model leaves the model's 4% of future at the right.
    expect(labView(c, moving, 1000, later, true).endUs).toBe(later + 0.04 * HOUR_US);
    expect(labView(labCase('live'), DEFAULT_LAB_SETTINGS, 1000, later, false).playheadUs).toBe(labCase('live').playheadUs);
  });
});
