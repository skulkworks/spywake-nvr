import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { previewCardAt } from '../src/ui/timeline/card';
import { CARD_HOVER_REST_MS, cardLeft, FrameGate, HoverRest } from '../src/ui/timeline/card-place';
import { prepareCoverageHistory } from '../src/ui/timeline/coverage';
import { labCase } from '../src/ui/timeline/lab/cases';
import { createTimelineView, xToTime } from '../src/ui/timeline/view';

describe('cardLeft', () => {
  it.each([
    // A 184 px card on a 1000 px track: centred over the anchor, held in by half its width at both ends.
    { anchor: 500, track: 1000, card: 184, left: 408 },
    { anchor: 92, track: 1000, card: 184, left: 0 },
    { anchor: 91, track: 1000, card: 184, left: 0 },
    { anchor: 0, track: 1000, card: 184, left: 0 },
    { anchor: -40, track: 1000, card: 184, left: 0 },
    { anchor: 908, track: 1000, card: 184, left: 816 },
    { anchor: 909, track: 1000, card: 184, left: 816 },
    { anchor: 1000, track: 1000, card: 184, left: 816 },
    { anchor: 1200, track: 1000, card: 184, left: 816 },
    { anchor: 93.5, track: 1000, card: 184, left: 1.5 },
    // The compact card.
    { anchor: 10, track: 812, card: 156, left: 0 },
    { anchor: 400, track: 812, card: 156, left: 322 },
    { anchor: 805, track: 812, card: 156, left: 656 },
    // A track exactly as wide as the card, and narrower: centred on the track whatever the anchor.
    { anchor: 0, track: 184, card: 184, left: 0 },
    { anchor: 150, track: 184, card: 184, left: 0 },
    { anchor: 60, track: 120, card: 184, left: -32 },
    { anchor: 0, track: 120, card: 184, left: -32 },
    { anchor: 120, track: 120, card: 184, left: -32 },
    { anchor: 5, track: 0, card: 156, left: -78 },
  ])('anchor $anchor on a $track px track, $card px card: left $left', ({ anchor, track, card, left }) => {
    expect(cardLeft(anchor, track, card)).toBe(left);
  });
});

describe('HoverRest', () => {
  const run = (steps: Array<['move', number, number] | ['timer', number] | ['end']>) => {
    const h = new HoverRest();
    const out: Array<{ shown: boolean; due: number | null }> = [];
    for (const s of steps) {
      if (s[0] === 'move') h.move(s[1], s[2]);
      else if (s[0] === 'timer') h.timer(s[1]);
      else h.end();
      out.push({ shown: h.shown, due: h.dueAtMs });
    }
    return out;
  };

  it('waits 120 ms', () => {
    expect(CARD_HOVER_REST_MS).toBe(120);
  });

  it.each([
    {
      name: 'shows after a rest of 120 ms',
      steps: [['move', 100, 0], ['timer', 119], ['timer', 120]] as const,
      want: [{ shown: false, due: 120 }, { shown: false, due: 120 }, { shown: true, due: null }],
    },
    {
      name: 'each move before then starts the rest again',
      steps: [['move', 100, 0], ['move', 106, 80], ['timer', 120], ['move', 112, 150], ['timer', 270]] as const,
      want: [
        { shown: false, due: 120 },
        { shown: false, due: 200 },
        { shown: false, due: 200 },
        { shown: false, due: 270 },
        { shown: true, due: null },
      ],
    },
    {
      name: 'a report at the same x (the view moving under a still pointer) is not movement',
      steps: [['move', 100, 0], ['move', 100, 60], ['timer', 120]] as const,
      want: [{ shown: false, due: 120 }, { shown: false, due: 120 }, { shown: true, due: null }],
    },
    {
      name: 'once shown it follows without waiting',
      steps: [['move', 100, 0], ['timer', 120], ['move', 300, 130], ['move', 301, 131]] as const,
      want: [{ shown: false, due: 120 }, { shown: true, due: null }, { shown: true, due: null }, { shown: true, due: null }],
    },
    {
      name: 'the end of the hover hides it, and the next hover waits again',
      steps: [['move', 100, 0], ['timer', 120], ['end'], ['move', 100, 500], ['timer', 600], ['timer', 620]] as const,
      want: [
        { shown: false, due: 120 },
        { shown: true, due: null },
        { shown: false, due: null },
        { shown: false, due: 620 },
        { shown: false, due: 620 },
        { shown: true, due: null },
      ],
    },
    {
      name: 'a timer with nothing waiting does nothing',
      steps: [['timer', 1000], ['move', 5, 1000], ['end'], ['timer', 2000]] as const,
      want: [{ shown: false, due: null }, { shown: false, due: 1120 }, { shown: false, due: null }, { shown: false, due: null }],
    },
  ])('$name', ({ steps, want }) => {
    expect(run(steps as unknown as Parameters<typeof run>[0])).toEqual(want);
  });
});

describe('FrameGate', () => {
  it('applies a value at once in a frame that has had none, and keeps later ones in the same frame for the next', () => {
    const applied: number[] = [];
    const g = new FrameGate<number>((v) => applied.push(v));
    g.offer(1, 100);
    expect(applied).toEqual([1]);
    expect(g.wantsFrame).toBe(false);
    g.offer(2, 100);
    g.offer(3, 100);
    expect(applied).toEqual([1]);
    expect(g.wantsFrame).toBe(true);
    // The next frame applies the newest kept value; another offer in that frame waits again.
    g.frame(116);
    expect(applied).toEqual([1, 3]);
    expect(g.wantsFrame).toBe(false);
    g.offer(4, 116);
    expect(applied).toEqual([1, 3]);
    g.frame(133);
    expect(applied).toEqual([1, 3, 4]);
    // A frame with nothing kept applies nothing.
    g.frame(150);
    expect(applied).toEqual([1, 3, 4]);
  });

  it('lets a value offered in a new frame replace one still kept from the last', () => {
    const applied: number[] = [];
    const g = new FrameGate<number>((v) => applied.push(v));
    g.offer(1, 100);
    g.offer(2, 100);
    // In the next frame, a value offered before the gate's own frame callback runs is applied at once...
    g.offer(3, 116);
    expect(applied).toEqual([1, 3]);
    // ...and the kept one is dropped, not applied after it.
    expect(g.wantsFrame).toBe(false);
    g.frame(116);
    expect(applied).toEqual([1, 3]);
  });

  it('applies at most once a frame however many values arrive', () => {
    const applied: Array<[number, number]> = [];
    let id = 0;
    const g = new FrameGate<number>((v) => applied.push([id, v]));
    for (let f = 0; f < 10; f++) {
      id = f * 16;
      g.frame(id);
      for (let i = 0; i < 5; i++) g.offer(f * 10 + i, id);
    }
    const perFrame = new Map<number, number>();
    for (const [frame] of applied) perFrame.set(frame, (perFrame.get(frame) ?? 0) + 1);
    expect(Math.max(...perFrame.values())).toBe(1);
    id = 160;
    g.frame(id);
    expect(applied.at(-1)).toEqual([160, 94]);
  });

  it('never applies twice in one frame when an offer is applied at once before the frame callback', () => {
    const applied: Array<[number, string]> = [];
    let id = 100;
    const g = new FrameGate<string>((v) => applied.push([id, v]));
    g.offer('v1', id);
    g.offer('v2', id);
    // Frame 116 starts; something else's frame callback (a glide, an edge pan) offers twice before the gate's runs.
    id = 116;
    g.offer('v3', id);
    g.offer('v4', id);
    g.frame(id);
    expect(applied).toEqual([
      [100, 'v1'],
      [116, 'v3'],
    ]);
    expect(g.wantsFrame).toBe(true);
    id = 133;
    g.frame(id);
    expect(applied.at(-1)).toEqual([133, 'v4']);
    expect(g.wantsFrame).toBe(false);
  });

  it('never applies twice in one frame id in any order of offers and frame callbacks', () => {
    // A small deterministic generator: offers and frame callbacks in every mix, frames in either order with offers.
    let seed = 7;
    const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
    for (let run = 0; run < 200; run++) {
      const applied: unknown[] = [];
      let id = 0;
      const g = new FrameGate<number>(() => applied.push(id));
      for (let step = 0; step < 60; step++) {
        const r = rnd();
        if (r < 0.2) id += 16;
        else if (r < 0.45) g.frame(id);
        else g.offer(step, id);
      }
      expect(new Set(applied).size, `run ${run}`).toBe(applied.length);
    }
  });

  it('applies a value it is told is immediate (the card going down) at once, even after an apply in the same frame', () => {
    const applied: Array<number | null> = [];
    const g = new FrameGate<number | null>((v) => applied.push(v), (v) => v === null);
    g.offer(1, 100);
    g.offer(2, 100);
    expect(g.wantsFrame).toBe(true);
    // The tab is hidden or the gesture ends in the same frame: down now, and the kept value is dropped.
    g.offer(null, 100);
    expect(applied).toEqual([1, null]);
    expect(g.wantsFrame).toBe(false);
    // No frame comes (a hidden tab); nothing else is applied.
    expect(applied).toEqual([1, null]);
    // Up again within the same frame: that frame has already moved the card, so it waits for the next.
    g.offer(3, 100);
    expect(applied).toEqual([1, null]);
    g.frame(116);
    expect(applied).toEqual([1, null, 3]);
  });

  it('works out the card at most once a frame: 10 pointer moves in one frame cost one previewCardAt (fix G)', () => {
    // As PreviewTrack does: the gate carries where the card goes and for what time, and the card's content is worked
    // out only when a value is let through.
    const c = labCase('busy');
    const history = prepareCoverageHistory({ ...c.coverage, nowUs: c.nowUs, loadedDays: c.loadedDays, timeZone: c.timeZone });
    const view = createTimelineView({ model: 'fixed', playheadUs: c.playheadUs, spanUs: 24 * 3600e6, widthPx: 1200 });
    let calls = 0;
    const content = (timeUs: number) => {
      calls += 1;
      return previewCardAt({ history, timeUs, nowUs: c.nowUs, view, interaction: 'hover' });
    };
    const shown: string[] = [];
    let id = 1000;
    const g = new FrameGate<number | null>(
      (t) => {
        if (t !== null) shown.push(content(t).timeText);
      },
      (t) => t === null,
    );
    for (let i = 0; i < 10; i++) g.offer(xToTime(view, 300 + 6 * i), id);
    expect(calls).toBe(1);
    // The newest is shown at the next frame, and only it.
    id = 1016;
    g.frame(id);
    expect(calls).toBe(2);
    expect(shown.at(-1)).toBe(content(xToTime(view, 354)).timeText);
  });

  it('applies every value at once with no frame id (no timeline)', () => {
    const applied: number[] = [];
    const g = new FrameGate<number>((v) => applied.push(v));
    g.offer(1, undefined);
    g.offer(2, undefined);
    expect(applied).toEqual([1, 2]);
  });

  it('drops what it kept on reset', () => {
    const applied: number[] = [];
    const g = new FrameGate<number>((v) => applied.push(v));
    g.offer(1, 5);
    g.offer(2, 5);
    g.reset();
    expect(g.wantsFrame).toBe(false);
    g.frame(6);
    expect(applied).toEqual([1]);
  });
});

describe('card tokens in tokens.css', () => {
  const css = readFileSync(new URL('../src/ui/tokens.css', import.meta.url), 'utf8');
  const block = (selector: string) => {
    const at = css.indexOf(selector + ' {');
    if (at < 0) throw new Error(`no ${selector} block`);
    const body = css.slice(css.indexOf('{', at) + 1, css.indexOf('}', at));
    return new Map([...body.matchAll(/(--sw-[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
  };
  const px = (m: Map<string, string>, n: string) => {
    const v = m.get(n);
    if (!v || !/^\d+(\.\d+)?px$/.test(v)) throw new Error(`${n} is ${v}`);
    return parseFloat(v);
  };
  const root = block(':root');
  const compact = new Map([...root, ...block('[data-card-size="compact"]')]);

  it.each([
    { name: 'normal', t: root, w: 184, h: 150, pw: 172, ph: 97 },
    { name: 'compact', t: compact, w: 156, h: 134, pw: 144, ph: 81 },
  ])('gives the $name card the design table: $w × $h, picture $pw × $ph', ({ t, w, h, pw, ph }) => {
    const pad = px(t, '--sw-card-pad');
    expect([px(t, '--sw-card-w'), px(t, '--sw-card-h'), px(t, '--sw-card-pic-w'), px(t, '--sw-card-pic-h'), pad]).toEqual([w, h, pw, ph, 6]);
    // The parts add up to the outer box, so nothing is left for content to push.
    expect(pad + pw + pad).toBe(w);
    const rows = px(t, '--sw-card-row1-gap') + px(t, '--sw-card-row1-h') + px(t, '--sw-card-row2-gap') + px(t, '--sw-card-row2-h');
    expect(pad + ph + rows + pad).toBe(h);
  });

  it('gives the rows and slots of the design table', () => {
    expect(
      ['--sw-card-row1-h', '--sw-card-row1-gap', '--sw-card-row2-h', '--sw-card-row2-gap', '--sw-card-dot', '--sw-card-time-w', '--sw-card-time-w-12h', '--sw-card-time-w-short', '--sw-card-time-w-short-12h', '--sw-card-icon', '--sw-card-icon-gap'].map(
        (n) => px(root, n),
      ),
    ).toEqual([18, 5, 16, 2, 8, 58, 80, 36, 58, 14, 3]);
  });
});
