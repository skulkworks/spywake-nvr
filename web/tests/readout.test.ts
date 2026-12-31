import { describe, expect, it } from 'vitest';
import {
  codecLabel, countersReset, exactSize, formatDropped, formatFps, formatLate, formatMbps, formatShare, formatTotals, rates,
  fpsStep, lateStep, mbpsStep, sizeLabel, steady, streamWhy, totals, viewFigures, ViewReadout, workShare, type Reading, type Step,
} from '../src/ui/readout';

const reading = (over: Partial<Reading> = {}): Reading => ({
  sampledAtMs: 1_000_000, scoredDrawn: 0, unclocked: 0, late: 0, dropped: 0, receivedBytes: 0,
  codec: 'hevc', width: 3840, height: 2160, profile: 'main', reason: 'size', ...over,
});

/** A steady stream: `fps` pictures and `bps` bits a second for `seconds` after `start`, with `extra` set as given. */
const after = (start: Reading, seconds: number, fps: number, bps: number, extra: Partial<Reading> = {}): Reading => ({
  ...start,
  sampledAtMs: start.sampledAtMs + seconds * 1000,
  scoredDrawn: start.scoredDrawn + fps * seconds,
  receivedBytes: start.receivedBytes + bps * seconds / 8,
  ...extra,
});

describe('rates between two readings', () => {
  it.each([
    { fps: 15, bps: 500_000, seconds: 1 },
    { fps: 20, bps: 6_000_000, seconds: 1 },
    { fps: 30, bps: 8_000_000, seconds: 1 },
    { fps: 15, bps: 500_000, seconds: 5 },
    { fps: 20, bps: 6_000_000, seconds: 5 },
    { fps: 30, bps: 8_000_000, seconds: 5 },
  ])('a steady stream at $fps pictures a second over $seconds s', ({ fps, bps, seconds }) => {
    const older = reading({ scoredDrawn: 1_000, receivedBytes: 9_000_000, late: 4, dropped: 2 });
    const newer = after(older, seconds, fps, bps);
    expect(rates(older, newer)).toEqual({ fps, mbps: bps / 1_000_000, late: 0, dropped: 0 });
  });

  it('the late share is of the pictures that could be judged, and dropped is the number over the interval', () => {
    const older = reading({ scoredDrawn: 100, unclocked: 10, late: 5, dropped: 1 });
    const newer = after(older, 2, 20, 0, { unclocked: 20, late: 7, dropped: 4 });
    // 40 drawn, 10 of them without a clock: 2 late of 30 judged.
    expect(rates(older, newer)).toEqual({ fps: 20, mbps: 0, late: 2 / 30, dropped: 3 });
  });

  it.each([
    ['the first reading alone', null, reading()],
    ['no time between the readings', reading(), reading()],
    ['less than half a second between them', reading(), reading({ sampledAtMs: 1_000_499, scoredDrawn: 10 })],
    ['readings in the wrong order', reading({ sampledAtMs: 1_002_000 }), reading()],
    ['more than ten seconds between them', reading(), reading({ sampledAtMs: 1_010_001, scoredDrawn: 200 })],
    ['a counter reset between them (the view was replaced)', reading({ scoredDrawn: 500, receivedBytes: 4_000 }), reading({ sampledAtMs: 1_001_000, scoredDrawn: 20, receivedBytes: 900_000 })],
    ['only the bytes went back', reading({ scoredDrawn: 10, receivedBytes: 4_000 }), reading({ sampledAtMs: 1_001_000, scoredDrawn: 30, receivedBytes: 100 })],
  ])('nothing is known from %s', (_, older, newer) => {
    expect(rates(older, newer)).toEqual({ fps: null, mbps: null, late: null, dropped: null });
  });

  it('the late share is unknown when no picture drawn could be judged, and the rest are known', () => {
    const older = reading({ scoredDrawn: 10, unclocked: 10 });
    expect(rates(older, after(older, 1, 20, 1_000_000, { unclocked: 30 }))).toEqual({ fps: 20, mbps: 1, late: null, dropped: 0 });
    expect(rates(older, after(older, 1, 0, 0))).toEqual({ fps: 0, mbps: 0, late: null, dropped: 0 });
  });

  it.each([
    ['scoredDrawn', true], ['unclocked', true], ['late', true], ['dropped', true], ['receivedBytes', true],
  ] as const)('a reset is a fall in %s', (counter, reset) => {
    const older = reading({ scoredDrawn: 5, unclocked: 5, late: 5, dropped: 5, receivedBytes: 5 });
    expect(countersReset(older, { ...older, [counter]: 4 })).toBe(reset);
    expect(countersReset(older, { ...older, [counter]: 6 })).toBe(false);
  });
});

describe('what is on screen', () => {
  it.each([
    [0, null], [-1, null], [240, 'SD'], [480, 'SD'], [576, 'SD'], [719, 'SD'], [720, 'HD'], [1080, 'HD'], [1440, 'HD'],
    [1944, 'HD'], [1999, 'HD'], [2000, '4K'], [2160, '4K'], [3840, '4K'],
  ])('a picture %i pixels tall is %s', (height, label) => {
    expect(sizeLabel(height)).toBe(label);
  });

  it.each([
    [3840, 2160, '3840 × 2160'], [640, 360, '640 × 360'], [0, 0, null], [640, 0, null],
  ])('the exact size of %i × %i', (width, height, label) => {
    expect(exactSize(width, height)).toBe(label);
  });

  it.each([['hevc', 'H.265'], ['avc', 'H.264'], [null, null]] as const)('the codec %s is %s', (codec, label) => {
    expect(codecLabel(codec)).toBe(label);
  });

  it.each([
    ['main', 'size', 'Main stream, chosen by the size drawn', false],
    ['sub', 'size', 'Sub stream, chosen by the size drawn', false],
    ['sub', 'decoder-pressure', 'Sub stream: the decoder could not keep up with main', true],
    ['main', 'decoder-pressure', 'Main stream, moving to sub: the decoder could not keep up', true],
    ['sub', 'line', 'Sub stream: the connection could not keep up with main', true],
    ['main', 'line', 'Main stream, moving to sub: the connection could not keep up', true],
    ['sub', 'codec', 'Sub stream: main stream not available or not playable in this browser', true],
    ['main', 'codec', 'Main stream: sub stream not available or not playable in this browser', true],
    ['main', 'application', 'Main stream, as asked', false],
    ['sub', 'application', 'Sub stream, as asked', false],
  ] as const)('%s chosen for %s', (profile, reason, text, fallback) => {
    expect(streamWhy(profile, reason)).toEqual({ text, fallback });
  });
});

describe('rounding', () => {
  it.each([
    [null, '– fps'], [0, '0 fps'], [0.49, '0 fps'], [0.5, '1 fps'], [14.5, '15 fps'], [19.49, '19 fps'], [19.5, '20 fps'], [29.7, '30 fps'],
  ])('%s pictures a second', (fps, text) => {
    expect(formatFps(fps)).toBe(text);
  });

  it.each([
    [null, '– Mbit/s'], [0, '0 Mbit/s'], [0.04, '<0.1 Mbit/s'], [0.05, '0.1 Mbit/s'], [0.5, '0.5 Mbit/s'], [6.04, '6.0 Mbit/s'],
    [6.05, '6.1 Mbit/s'], [9.94, '9.9 Mbit/s'], [9.95, '10 Mbit/s'], [10.49, '10 Mbit/s'], [10.5, '11 Mbit/s'], [98.4, '98 Mbit/s'],
  ])('%s megabits a second', (mbps, text) => {
    expect(formatMbps(mbps)).toBe(text);
  });

  it.each([
    [null, '– late'], [0, '0% late'], [0.001, '<1% late'], [0.0049, '<1% late'], [0.005, '1% late'], [0.0249, '2% late'],
    [0.025, '3% late'], [1, '100% late'],
  ])('a late share of %s', (share, text) => {
    expect(formatLate(share)).toBe(text);
  });

  it.each([[null, '– dropped'], [0, '0 dropped'], [3, '3 dropped']])('%s dropped', (dropped, text) => {
    expect(formatDropped(dropped)).toBe(text);
  });

  it.each([[null, '–'], [0, '0%'], [0.0004, '<0.1%'], [0.0005, '0.1%'], [0.0034, '0.3%'], [0.0123, '1.2%']])('a work share of %s', (share, text) => {
    expect(formatShare(share)).toBe(text);
  });

  it('steady at 10 Mbit/s: the finer step decides across the boundary, either way', () => {
    expect(steady(10, 9.5, mbpsStep)).toBe(9.5);
    expect(steady(10.2, 9.9, mbpsStep)).toBe(9.9);
    expect(steady(10, 10.6, mbpsStep)).toBe(10);
    expect(steady(10, 10.8, mbpsStep)).toBe(10.8);
    expect(steady(9.9, 10.4, mbpsStep)).toBe(10.4);
    expect(steady(9.96, 10.4, mbpsStep)).toBe(9.96);
    expect([mbpsStep(9.94), mbpsStep(9.95), mbpsStep(10), mbpsStep(12)]).toEqual([0.1, 1, 1, 1]);
  });

  it('late and dropped stand out only above their thresholds, as shown', () => {
    const at = (late: number | null, dropped: number | null) => {
      const figures = viewFigures(reading(), { fps: 20, mbps: 6, late, dropped });
      return [figures.lateWarn, figures.droppedWarn];
    };
    expect(at(0.024, 1)).toEqual([false, false]);
    expect(at(0.025, 2)).toEqual([true, true]);
    expect(at(null, null)).toEqual([false, false]);
  });
});

describe('one view over time', () => {
  it('shows "–" for the rates until a second reading, then the steady rate, and keeps its object while nothing changes', () => {
    const view = new ViewReadout();
    let at = reading({ scoredDrawn: 300, receivedBytes: 1_000_000 });
    const first = view.read(at);
    expect(first).toMatchObject({ size: '4K', exact: '3840 × 2160', codec: 'H.265', fps: '– fps', mbps: '– Mbit/s', late: '– late', dropped: '– dropped' });
    expect(first.values).toEqual({ fps: null, mbps: null, late: null, dropped: null });
    const shown: string[] = [];
    let previous = first;
    let unchanged = 0;
    for (let second = 1; second <= 12; second++) {
      // 20 pictures a second, one more or less in some seconds, as a real stream's draws fall.
      const drawn = second % 3 === 0 ? 21 : second % 3 === 1 ? 19 : 20;
      at = after(at, 1, drawn, 6_200_000 + (second % 2 ? 150_000 : -150_000));
      const figures = view.read(at);
      if (figures === previous) unchanged++;
      previous = figures;
      shown.push(`${figures.fps} · ${figures.mbps}`);
    }
    expect(new Set(shown.slice(2))).toEqual(new Set(['20 fps · 6.2 Mbit/s']));
    expect(unchanged).toBeGreaterThanOrEqual(9);
  });

  it('starts again when the counters fall (a replaced view) and when a reading is older than the last', () => {
    const view = new ViewReadout();
    const start = reading({ scoredDrawn: 900, receivedBytes: 5_000_000 });
    view.read(start);
    expect(view.read(after(start, 1, 20, 6_000_000)).fps).toBe('20 fps');
    const replaced = reading({ sampledAtMs: start.sampledAtMs + 2_000, scoredDrawn: 5, receivedBytes: 10_000 });
    expect(view.read(replaced).fps).toBe('– fps');
    expect(view.read(after(replaced, 1, 15, 500_000)).fps).toBe('15 fps');
    expect(view.read(reading({ sampledAtMs: start.sampledAtMs, scoredDrawn: 200, receivedBytes: 900_000 })).fps).toBe('– fps');
  });

  it('a reading with the same time as the last adds nothing and is compared with the oldest kept', () => {
    const view = new ViewReadout();
    const start = reading();
    view.read(start);
    const next = after(start, 1, 30, 8_000_000);
    expect(view.read(next).fps).toBe('30 fps');
    expect(view.read(next).fps).toBe('30 fps');
  });

  it('takes the rates over at most the last five seconds', () => {
    const view = new ViewReadout();
    let at = reading();
    view.read(at);
    for (let second = 0; second < 6; second++) view.read(at = after(at, 1, 30, 0));
    // The stream stops: after five quiet seconds nothing of the old rate is left in the window.
    for (let second = 0; second < 4; second++) expect(view.read(at = after(at, 1, 0, 0)).fps).not.toBe('0 fps');
    expect(view.read(at = after(at, 1, 0, 0)).fps).toBe('0 fps');
  });

  it('what is on screen follows the newest reading', () => {
    const view = new ViewReadout();
    view.read(reading());
    expect(view.read(reading({ sampledAtMs: 1_001_000, codec: 'avc', width: 640, height: 360, profile: 'sub', reason: 'decoder-pressure' })))
      .toMatchObject({ size: 'SD', exact: '640 × 360', codec: 'H.264', profile: 'sub', why: 'Sub stream: the decoder could not keep up with main', fallback: true });
  });
});

describe('the page’s work and the totals', () => {
  it.each([
    [null, { pageMs: 1_000, workMs: 5 }, null],
    [{ pageMs: 1_000, workMs: 5 }, { pageMs: 1_000, workMs: 6 }, null],
    [{ pageMs: 1_000, workMs: 5 }, { pageMs: 2_000, workMs: 9 }, 0.004],
    [{ pageMs: 1_000, workMs: 5 }, { pageMs: 2_000, workMs: 1 }, null],
    [{ pageMs: 1_000, workMs: 5 }, { pageMs: 12_001, workMs: 9 }, null],
    [{ pageMs: 1_000, workMs: 5 }, { pageMs: 2_000, workMs: 2_505.5 }, null],
  ])('work share from %j to %j', (older, newer, share) => {
    expect(workShare(older, newer)).toBe(share);
  });

  it('adds the views playing, and is unknown while any of them is', () => {
    const view = (fps: number | null, mbps: number | null) => ({ values: { fps, mbps, late: null, dropped: null } });
    expect(totals([])).toEqual({ playing: 0, fps: 0, mbps: 0 });
    expect(totals([view(20, 6.2), view(15, 0.5), view(19.67, 6.01)])).toEqual({ playing: 3, fps: 54.67, mbps: 12.71 });
    expect(totals([view(20, 6.2), view(null, null)])).toEqual({ playing: 2, fps: null, mbps: null });
    expect(formatTotals({ playing: 4, fps: 80, mbps: 24.8 }, 0.0034)).toBe('4 playing · 80 fps · 25 Mbit/s · page 0.3%');
    expect(formatTotals({ playing: 2, fps: null, mbps: null }, null)).toBe('2 playing · – fps · – Mbit/s · page –');
  });
});

/** The texts shown for a run of rates over the window, one reading each, as `ViewReadout` steadies them. */
function shownAs(values: (number | null)[], step: Step, format: (value: number | null) => string) {
  let shown: number | null = null;
  return values.map((value) => format(shown = steady(shown, value, step)));
}
/** The number a text shows, for comparing with the rate ("<1%" and "<0.1" as zero). */
const written = (text: string) => text.startsWith('<') ? 0 : parseFloat(text);

describe('figures that never stick', () => {
  it('a rate that is exactly zero is shown as zero on that reading, and a rate that leaves zero is shown on that reading', () => {
    expect(shownAs([1 / 200, 0], lateStep, formatLate)).toEqual(['1% late', '0% late']);
    expect(shownAs([1 / 250, 0], lateStep, formatLate)).toEqual(['<1% late', '0% late']);
    expect(shownAs([0.5, 0], fpsStep, formatFps)).toEqual(['1 fps', '0 fps']);
    expect(shownAs([0.05, 0], mbpsStep, formatMbps)).toEqual(['0.1 Mbit/s', '0 Mbit/s']);
    expect(shownAs([0, 0.6], fpsStep, formatFps)).toEqual(['0 fps', '1 fps']);
    expect(shownAs([0, 0.04], mbpsStep, formatMbps)).toEqual(['0 Mbit/s', '<0.1 Mbit/s']);
    expect(shownAs([0, 0.004], lateStep, formatLate)).toEqual(['0% late', '<1% late']);
  });

  it('a view one late in 200 and then never late again comes back to 0% late as the window empties', () => {
    const view = new ViewReadout();
    let at = reading({ scoredDrawn: 1_000 });
    view.read(at);
    at = after(at, 1, 200, 0, { late: 1 });
    const texts = [view.read(at).late];
    for (let second = 0; second < 6; second++) texts.push(view.read(at = after(at, 1, 200, 0)).late);
    expect(texts[0]).toBe('1% late');
    expect(texts.at(-1)).toBe('0% late');
  });

  it('a figure shown is never a whole display step or more from the rate over the window, across 10 Mbit/s either way', () => {
    expect(shownAs([19.49, 19.99], fpsStep, formatFps)).toEqual(['19 fps', '20 fps']);
    expect(shownAs([10, 9.5], mbpsStep, formatMbps)).toEqual(['10 Mbit/s', '9.5 Mbit/s']);
    expect(shownAs([9.5, 10.4], mbpsStep, formatMbps)).toEqual(['9.5 Mbit/s', '10 Mbit/s']);
    // A slow sweep up and down through each figure's range, a little at a time: every text within one step.
    const sweep = (from: number, to: number, by: number) => {
      const up: number[] = [];
      for (let value = from; value <= to; value += by) up.push(Math.round(value * 10_000) / 10_000);
      return [...up, ...up.slice().reverse()];
    };
    const check = (values: number[], step: Step, format: (value: number | null) => string, scale = 1) => {
      shownAs(values, step, format).forEach((text, index) => {
        const rate = values[index];
        const shown = written(text) / scale;
        expect(Math.abs(shown - rate), `${rate} shown as ${text}`).toBeLessThan(Math.max(step(rate), step(shown)) - 1e-9);
        expect(Math.abs(shown - rate), `${rate} shown as ${text}`).toBeLessThan(text.startsWith('<') ? Infinity : step(rate) + 1e-9);
      });
    };
    check(sweep(0, 40, 0.13), fpsStep, formatFps);
    check(sweep(8, 12, 0.03), mbpsStep, formatMbps);
    check(sweep(0, 0.06, 0.0013), lateStep, formatLate, 100);
  });

  it('a rate sitting on a rounding boundary and moving a little each second does not flip the text each second', () => {
    const alternate = (a: number, b: number) => Array.from({ length: 10 }, (_, index) => index % 2 ? b : a);
    expect(new Set(shownAs(alternate(19.49, 19.51), fpsStep, formatFps))).toEqual(new Set(['19 fps']));
    expect(new Set(shownAs(alternate(6.249, 6.251), mbpsStep, formatMbps))).toEqual(new Set(['6.2 Mbit/s']));
    expect(new Set(shownAs(alternate(0.02499, 0.02501), lateStep, formatLate))).toEqual(new Set(['2% late']));
  });

  it('the warning colour always agrees with the number shown beside it', () => {
    const run = (values: number[]) => {
      let shown: number | null = null;
      return values.map((late) => {
        shown = steady(shown, late, lateStep);
        const figures = viewFigures(reading(), { fps: 20, mbps: 6, late: shown, dropped: 0 });
        return { text: figures.late, warn: figures.lateWarn };
      });
    };
    expect(run([5 / 200, 4 / 190])).toEqual([{ text: '3% late', warn: true }, { text: '2% late', warn: false }]);
    for (const { text, warn } of run([0, 0.01, 0.022, 0.026, 0.024, 0.031, 0.02, 0.025, 0.018, 0.035, 0.0249])) {
      expect(warn, text).toBe(written(text) > 2);
    }
  });

  it('a figure that becomes known or unknown changes at once', () => {
    expect(shownAs([null, 20, null, 15], fpsStep, formatFps)).toEqual(['– fps', '20 fps', '– fps', '15 fps']);
    expect(shownAs([6.2, null], mbpsStep, formatMbps)).toEqual(['6.2 Mbit/s', '– Mbit/s']);
  });
});

describe('stats that stop coming', () => {
  it('shows "–" for the rates once the view’s stats have not moved on for more than three seconds, and recovers from two fresh readings', () => {
    const view = new ViewReadout();
    let now = 50_000;
    const reading0 = reading({ sampledAtMs: 1_000_000 });
    const reading1 = after(reading0, 1, 20, 6_000_000);
    view.read(reading0, now);
    expect(view.read(reading1, now += 1_000).fps).toBe('20 fps');
    // The worker stops: the page keeps reading the same stats.
    for (let second = 1; second <= 3; second++) expect(view.read(reading1, now += 1_000).fps, `${second} s on`).toBe('20 fps');
    const stale = view.read(reading1, now += 1_000);
    expect(stale).toMatchObject({ fps: '– fps', mbps: '– Mbit/s', late: '– late', dropped: '– dropped', size: '4K', codec: 'H.265' });
    expect(view.read(reading1, now += 1_000).fps, 'still none').toBe('– fps');
    // It starts again: the first fresh reading alone says nothing, the second gives the rates.
    const reading2 = after(reading1, 6, 20, 6_000_000);
    expect(view.read(reading2, now += 1_000).fps).toBe('– fps');
    expect(view.read(after(reading2, 1, 15, 500_000), now += 1_000)).toMatchObject({ fps: '15 fps', mbps: '0.5 Mbit/s' });
  });
});

describe('a change of stream', () => {
  const main = { profile: 'main', codec: 'hevc', width: 3840, height: 2160 } as const;
  const sub = { profile: 'sub', codec: 'avc', width: 640, height: 360 } as const;

  it.each([
    ['4K main to SD sub', main, 20, 6_000_000, sub, 15, 500_000],
    ['SD sub to 4K main', sub, 15, 500_000, main, 20, 6_000_000],
  ] as const)('%s: every figure shown belongs to the stream named beside it', (_, from, fromFps, fromBps, to, toFps, toBps) => {
    const view = new ViewReadout();
    let at = reading({ ...from, scoredDrawn: 5_000, receivedBytes: 90_000_000 });
    const shown: { size: string; fps: number | null; mbps: number | null }[] = [];
    const read = () => { const figures = view.read(at); shown.push({ size: figures.size, fps: figures.values.fps, mbps: figures.values.mbps }); };
    read();
    for (let second = 0; second < 6; second++) { at = after(at, 1, fromFps, fromBps); read(); }
    for (let second = 0; second < 8; second++) { at = after(at, 1, toFps, toBps, to); read(); }
    const fromSize = from.height === 2160 ? '4K' : 'SD';
    const toSize = to.height === 2160 ? '4K' : 'SD';
    for (const { size, fps, mbps } of shown) {
      const [rate, bits] = size === toSize ? [toFps, toBps] : [fromFps, fromBps];
      if (fps !== null) expect(fps, `${size} at ${fps} fps`).toBe(rate);
      if (mbps !== null) expect(mbps, `${size} at ${mbps} Mbit/s`).toBe(bits / 1_000_000);
    }
    // One reading of "–" after the switch is the cost; then the new stream's own rates.
    const switched = shown.findIndex(({ size }) => size === toSize);
    expect(shown[switched].fps).toBeNull();
    expect(shown[switched + 1]).toEqual({ size: toSize, fps: toFps, mbps: toBps / 1_000_000 });
    expect(shown.slice(0, switched).every(({ size }) => size === fromSize)).toBe(true);
  });
});
