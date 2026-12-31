import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { buildCoverageLayout, prepareCoverage, type TimelineRegion } from '../../src/ui/timeline/coverage';
import { loadingStretches } from '../../src/ui/timeline/days';
import { timelineTicks } from '../../src/ui/timeline/ticks';
import { DAY_US, HOUR_US, MIN_US } from '../../src/ui/timeline/units';
import { playheadX, timeToX, type TimelineView } from '../../src/ui/timeline/view';
import { motionWakeDelayMs } from '../../src/ui/timeline/track-redraw';
import {
  DEFAULT_LAB_SETTINGS,
  formatLabHash,
  LAB_CASES,
  labCase,
  labView,
  type LabCase,
  type LabSettings,
} from '../../src/ui/timeline/lab/cases';

// The timeline track, on its lab page at /#timeline-lab, served by the fixture recorder under the real
// content policy. Every check reads pixels from the canvas at positions worked out from the timeline model.

let fixture: RecorderFixture;
const problems: string[] = [];

test.beforeAll(async () => {
  fixture = await RecorderFixture.start(0);
});

test.afterAll(async () => {
  await fixture?.close();
});

test.beforeEach(async ({ context, page }) => {
  await useLoopbackApp(context, fixture.origin);
  problems.length = 0;
  page.on('console', (msg) => {
    if (msg.type() === 'error') problems.push(`console: ${msg.text()}`);
  });
  page.on('pageerror', (err) => problems.push(`page: ${err.message}`));
  page.on('request', (req) => {
    const url = new URL(req.url());
    if (url.pathname !== '/' && !url.pathname.startsWith('/assets/')) problems.push(`request: ${url.pathname}`);
  });
  await page.addInitScript(() => {
    document.addEventListener('securitypolicyviolation', (event) => {
      console.error(`CSP violation: ${event.violatedDirective} ${event.blockedURI}`);
    });
  });
});

test.afterEach(async ({ page }) => {
  const policy = await page.evaluate(() => ({
    styleElements: document.querySelectorAll('style').length,
    inlineStyles: [...document.querySelectorAll('[style]')].map((e) => e.outerHTML.slice(0, 80)),
    badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
  }));
  expect(policy).toEqual({ styleElements: 0, inlineStyles: [], badImages: 0 });
  expect(problems).toEqual([]);
});

type RGBA = [number, number, number, number];

interface Track {
  /** CSS width of the track, as the lab measured it. */
  width: number;
  height: number;
  backingWidth: number;
  backingHeight: number;
  dpr: number;
  tokens: Record<string, string>;
}

const TOKEN_NAMES = [
  '--sw-well', '--sw-coverage', '--sw-coverage-sub', '--sw-before-oldest', '--sw-future', '--sw-live', '--sw-playhead',
  '--sw-midnight-line', '--sw-tick', '--sw-track-head', '--sw-track-well', '--sw-track-hit', '--sw-1',
  '--sw-playhead-w', '--sw-playhead-ring', '--sw-playhead-knob', '--sw-chrome', '--sw-coverage-edge',
  '--sw-coverage-sub-edge', '--sw-gap-line', '--sw-loading-hatch', '--sw-track-edge', '--sw-track-dash',
  '--sw-track-dash-gap',
];

async function open(page: Page, settings: Partial<LabSettings>, viewportWidth = 1440): Promise<Track> {
  await page.setViewportSize({ width: viewportWidth, height: 700 });
  const s = { ...DEFAULT_LAB_SETTINGS, ...settings };
  // A fresh document each time: going to another fragment of the same page would keep the last picture until the
  // next frame, and these checks must read the new one.
  await page.goto('about:blank');
  await page.goto(fixture.origin + '/' + formatLabHash(s));
  await page.waitForFunction(() => {
    const lab = (window as Window & { swTrackLab?: { draws: number; width: number } }).swTrackLab;
    return !!lab && lab.draws > 0 && lab.width > 0;
  });
  return measure(page);
}

async function measure(page: Page): Promise<Track> {
  return page.evaluate((names) => {
    const root = document.querySelector('.sw-track') as HTMLElement;
    const canvas = root.querySelector('canvas') as HTMLCanvasElement;
    const rect = root.getBoundingClientRect();
    const style = getComputedStyle(root);
    const lab = (window as Window & { swTrackLab?: { width: number } }).swTrackLab!;
    return {
      width: lab.width,
      height: rect.height,
      backingWidth: canvas.width,
      backingHeight: canvas.height,
      dpr: window.devicePixelRatio,
      tokens: Object.fromEntries(names.map((n) => [n, style.getPropertyValue(n).trim()])),
    };
  }, TOKEN_NAMES);
}

const draws = (page: Page) =>
  page.evaluate(() => (window as Window & { swTrackLab?: { draws: number } }).swTrackLab!.draws);

/** Pixels at device positions on the track's canvas. */
async function pixels(page: Page, points: Array<[number, number]>): Promise<RGBA[]> {
  return page.evaluate((pts) => {
    const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
    const ctx = canvas.getContext('2d')!;
    return pts.map(([x, y]) => [...ctx.getImageData(x, y, 1, 1).data] as RGBA);
  }, points);
}

/** One device row of the canvas, from column `x0` for `count` columns. */
async function row(page: Page, y: number, x0: number, count: number): Promise<RGBA[]> {
  return page.evaluate(([y, x0, count]) => {
    const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
    const d = canvas.getContext('2d')!.getImageData(x0, y, count, 1).data;
    const out: RGBA[] = [];
    for (let i = 0; i < count; i++) out.push([d[i * 4], d[i * 4 + 1], d[i * 4 + 2], d[i * 4 + 3]]);
    return out;
  }, [y, x0, count] as const);
}

/** Reads a computed colour: Chrome gives custom properties back as #rgb, #rrggbb or #rrggbbaa, WebKit as written. */
function colour(css: string): RGBA {
  const hex = /^#([0-9a-f]{3,8})$/i.exec(css);
  if (hex) {
    const h = hex[1].length <= 4 ? [...hex[1]].map((d) => d + d).join('') : hex[1];
    const n = [0, 2, 4, 6].map((i) => (i < h.length ? parseInt(h.slice(i, i + 2), 16) : 255));
    return n as RGBA;
  }
  const m = /^rgba?\(([^)]+)\)$/.exec(css);
  if (!m) throw new Error(`cannot read colour ${css}`);
  const [r, g, b, a = '1'] = m[1].split(/[\s,/]+/).filter(Boolean);
  return [Number(r), Number(g), Number(b), Math.round(Number(a) * 255)];
}

/** `top` drawn over an opaque `bottom`. */
function over(top: RGBA, bottom: RGBA): RGBA {
  const a = top[3] / 255;
  return [0, 1, 2].map((i) => Math.round(top[i] * a + bottom[i] * (1 - a))).concat(255) as RGBA;
}

function expectColour(got: RGBA, want: RGBA, what: string, tolerance = 3): void {
  const off = got.some((v, i) => Math.abs(v - want[i]) > tolerance);
  expect(off, `${what}: got ${got.join(',')}, want ${want.join(',')}`).toBe(false);
}

/** What the model says the lab draws for a case at the track's width. */
function model(c: LabCase, s: Partial<LabSettings>, width: number, nowUs = c.nowUs) {
  const settings = { ...DEFAULT_LAB_SETTINGS, ...s, caseId: c.id };
  const view = labView(c, settings, width, nowUs);
  const prepared = prepareCoverage({ ...c.coverage, nowUs, loadedDays: c.loadedDays, timeZone: c.timeZone });
  const layout = buildCoverageLayout(prepared, view);
  const loading = loadingStretches(view, c.timeZone, nowUs, c.loadedDays, prepared.earliestUs);
  return { view, layout, loading, ticks: timelineTicks(view, c.timeZone), playhead: playheadX(view) };
}

/** A point well inside the widest of `regions`, away from the playhead and midnight lines; null when none is wide enough. */
function inside(regions: readonly Pick<TimelineRegion, 'x1' | 'x2'>[], view: TimelineView, avoid: number[]): number | null {
  let best: number | null = null;
  let bestRoom = 0;
  for (const r of regions) {
    const a = Math.max(r.x1, 0) + 6;
    const b = Math.min(r.x2, view.widthPx) - 6;
    if (b - a < 4) continue;
    for (const x of [(a + b) / 2, a + (b - a) / 4, a + (3 * (b - a)) / 4, a + 2, b - 2]) {
      const room = Math.min(...avoid.map((v) => Math.abs(v - x)), x - a + 6, b + 6 - x);
      if (room > bestRoom && avoid.every((v) => Math.abs(v - x) > 5)) {
        best = x;
        bestRoom = room;
      }
    }
  }
  return best;
}

// Where a line should be is worked out here from the model's x and the ratio, not with the code's own snapping: a line
// of n device columns is centred on x × ratio to within half a device pixel.

/** A hairline's width in device pixels, as the design gives it: one device pixel, two at 3× and above. */
const hairline = (dpr: number) => (dpr >= 3 ? 2 : 1);

/** Whether a pixel is `want` to within `tolerance` in every channel. */
const near = (want: RGBA, tolerance = 1) => (p: RGBA) => p.every((v, i) => Math.abs(v - want[i]) <= tolerance);

/** The device columns, counted from `x0`, whose pixel in `strip` passes `lit`. */
function litColumns(strip: RGBA[], x0: number, lit: (p: RGBA) => boolean): number[] {
  return strip.flatMap((p, i) => (lit(p) ? [x0 + i] : []));
}

/** Checks `columns` are one run of `count` device columns whose middle is within half a device pixel of `xCss` × ratio. */
function expectLineAt(columns: number[], count: number, xCss: number, dpr: number, what: string): void {
  expect(columns.length, `${what}: columns ${columns.join(',')}`).toBe(count);
  expect(columns[columns.length - 1] - columns[0], `${what}: columns ${columns.join(',')}`).toBe(count - 1);
  const middle = (columns[0] + columns[columns.length - 1] + 1) / 2;
  expect(Math.abs(middle - xCss * dpr), `${what}: middle ${middle} for x ${xCss.toFixed(3)} × ${dpr}`).toBeLessThanOrEqual(0.5);
}

const range = (from: number, to: number) => Array.from({ length: to - from }, (_, i) => from + i);

test('draws every named case in the token colours at points worked out from the model', async ({ page }) => {
  const seen = new Map<string, Set<string>>();
  for (const c of LAB_CASES) {
    const t = await open(page, { caseId: c.id });
    const m = model(c, {}, t.width);
    const tok = (n: string) => colour(t.tokens[n]);
    const well = tok('--sw-well');
    const head = Number.parseFloat(t.tokens['--sw-track-head']);
    const y = Math.round((head + 6) * t.dpr);
    const avoid = [m.playhead, ...m.ticks.filter((k) => k.isMidnight).map((k) => k.x)];
    const regions: Array<[string, readonly Pick<TimelineRegion, 'x1' | 'x2'>[], RGBA]> = [
      ['recorded', m.layout.recorded, over(tok('--sw-coverage'), well)],
      ['sub-only', m.layout.subOnly, over(tok('--sw-coverage-sub'), well)],
      ['gap', m.layout.gaps, well],
      ['before the oldest footage', m.layout.beforeOldest ? [m.layout.beforeOldest] : [], over(tok('--sw-before-oldest'), well)],
      [
        'nothing recorded',
        m.layout.noFootage ? [{ x1: 0, x2: m.layout.future?.x1 ?? t.width }] : [],
        over(tok('--sw-before-oldest'), well),
      ],
      ['future', m.layout.future ? [m.layout.future] : [], over(tok('--sw-future'), well)],
    ];
    const kinds = new Set<string>();
    for (const [name, list, want] of regions) {
      const x = inside(list, m.view, avoid);
      if (x === null) continue;
      kinds.add(name);
      const [got] = await pixels(page, [[Math.floor(x * t.dpr), y]]);
      expectColour(got, want, `${c.id}: ${name} at x=${x.toFixed(1)}`);
    }
    // The playhead, green while live and white otherwise: 2 px of device columns centred on the model's x.
    const x0 = Math.floor(m.playhead * t.dpr) - 4 * t.dpr;
    const around = await row(page, y, x0, 8 * t.dpr);
    expectLineAt(litColumns(around, x0, near(tok(c.live ? '--sw-live' : '--sw-playhead'))), 2 * t.dpr, m.playhead, t.dpr, `${c.id}: playhead`);
    kinds.add(c.live ? 'live playhead' : 'playhead');
    // Days still loading, read from the canvas: inside the stretch both the hatch's stripes and the well between them.
    for (const s of m.loading) {
      const a = Math.max(s.x1, 0) + 3;
      const b = Math.min(s.x2, t.width) - 3;
      if (b - a < 20) continue;
      const from = Math.floor(a * t.dpr);
      const strip = (await row(page, y, from, Math.floor(Math.min(b - a, 36) * t.dpr))).filter(
        (_, i) => avoid.every((v) => Math.abs((from + i) / t.dpr - v) > 4),
      );
      const stripes = strip.filter(near(over(tok('--sw-loading-hatch'), well), 3)).length;
      const bare = strip.filter(near(well, 3)).length;
      expect(stripes, `${c.id}: hatch stripes in the loading stretch`).toBeGreaterThan(0);
      expect(bare, `${c.id}: well between the hatch's stripes`).toBeGreaterThan(0);
      kinds.add('loading');
    }
    seen.set(c.id, kinds);
  }
  // Each case shows what it is named for.
  const has = (id: string, ...kinds: string[]) => expect([...seen.get(id)!], id).toEqual(expect.arrayContaining(kinds));
  has('normal', 'recorded', 'gap', 'playhead');
  has('live', 'recorded', 'future', 'live playhead');
  has('stopped', 'recorded', 'gap', 'future', 'live playhead');
  has('sub-only', 'recorded', 'sub-only', 'playhead');
  has('midnight', 'recorded', 'future', 'loading', 'live playhead');
  has('before-oldest', 'before the oldest footage', 'recorded', 'playhead');
  has('nothing', 'nothing recorded', 'future', 'live playhead');
  has('dst-23h', 'recorded', 'gap', 'playhead');
  has('dst-25h', 'recorded', 'gap', 'playhead');
  // At 24 h the busy day's runs and gaps are a pixel or two wide: too narrow to sample inside.
  has('busy', 'future', 'live playhead');
  has('paused-back', 'recorded', 'playhead');
  has('open-gap', 'recorded', 'gap', 'loading', 'playhead');
});

/** Device pixels in a box that differ from `bare` by more than a little. */
async function differing(page: Page, x0: number, y0: number, w: number, h: number, bare: RGBA): Promise<number> {
  let n = 0;
  for (let y = y0; y < y0 + h; y++) {
    for (const p of await row(page, y, x0, w)) if (p.some((v, i) => Math.abs(v - bare[i]) > 8)) n++;
  }
  return n;
}

test('labels a wide gap and leaves a narrow one bare', async ({ page }) => {
  const c = labCase('normal');
  const t = await open(page, { caseId: c.id });
  const m = model(c, {}, t.width);
  const well = colour(t.tokens['--sw-well']);
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
  const middle = head + wellH / 2;
  const wide = m.layout.gaps.find((g) => g.showLabel);
  const narrow = m.layout.gaps.find((g) => !g.showLabel && g.x2 - g.x1 > 20);
  expect(wide?.label).toBe('No recording · 15m');
  expect(narrow).toBeTruthy();
  const box = (g: { x1: number; x2: number }, halfWidth: number) => {
    const cx = (Math.max(g.x1, 0) + Math.min(g.x2, t.width)) / 2;
    return [Math.round((cx - halfWidth) * t.dpr), Math.round((middle - 6) * t.dpr), Math.round(2 * halfWidth * t.dpr), Math.round(12 * t.dpr)];
  };
  const [wx, wy, ww, wh] = box(wide!, 40);
  expect(await differing(page, wx, wy, ww, wh, well)).toBeGreaterThan(40);
  const [nx, ny, nw, nh] = box(narrow!, (narrow!.x2 - narrow!.x1) / 2 - 4);
  expect(await differing(page, nx, ny, nw, nh, well)).toBe(0);
});

for (const spanUs of [5 * MIN_US, HOUR_US, DAY_US]) {
  test(`puts each tick line at the x the model gives at ${spanUs / MIN_US} min`, async ({ page }) => {
    const c = labCase('normal');
    const t = await open(page, { caseId: c.id, spanUs });
    const m = model(c, { spanUs }, t.width);
    const head = Number.parseFloat(t.tokens['--sw-track-head']);
    const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
    const tickY = Math.round((head + wellH + Number.parseFloat(t.tokens['--sw-1']) + 1) * t.dpr);
    const labelled = m.ticks.filter((k) => k.x > 8 && k.x < t.width - 8 && Math.abs(k.x - m.playhead) > 6);
    expect(labelled.length).toBeGreaterThan(3);
    for (const k of labelled) {
      const x0 = Math.floor(k.x * t.dpr) - 4;
      const strip = await row(page, tickY, x0, 9);
      expectLineAt(litColumns(strip, x0, (p) => p[3] > 0), hairline(t.dpr), k.x, t.dpr, `tick ${k.label} at x=${k.x.toFixed(2)}`);
    }
  });
}

for (const id of ['dst-23h', 'dst-25h']) {
  test(`puts the midnight line on local midnight on the ${id.slice(4)} day in America/Boise`, async ({ page }) => {
    const c = labCase(id);
    const t = await open(page, { caseId: c.id });
    const m = model(c, {}, t.width);
    const midnights = m.ticks.filter((k) => k.isMidnight);
    expect(midnights.length).toBeGreaterThan(0);
    const head = Number.parseFloat(t.tokens['--sw-track-head']);
    const y = Math.round((head + 6) * t.dpr);
    const lineColour = colour(t.tokens['--sw-midnight-line']);
    for (const k of midnights) {
      const x0 = Math.floor(k.x * t.dpr) - 3;
      const strip = await row(page, y, x0, 7);
      const [left, right] = [strip[0], strip[6]];
      expectColour(left, right, `${k.label}: the well either side of the line`);
      const lit = litColumns(strip, x0, near(over(lineColour, left), 3));
      expectLineAt(lit, hairline(t.dpr), k.x, t.dpr, `${k.label}: the midnight line`);
    }
    // The label is the weekday and date of the day that starts there.
    expect(midnights.map((k) => k.label)).toEqual(id === 'dst-23h' ? ['Sun 8', 'Mon 9'] : ['Mon 2']);
  });
}

for (const deviceScaleFactor of [1, 2]) {
  test.describe(`at device pixel ratio ${deviceScaleFactor}`, () => {
    test.use({ deviceScaleFactor });

    test('sizes the backing store to the element times the ratio and draws a hairline one device pixel wide', async ({ page }) => {
      const c = labCase('normal');
      const t = await open(page, { caseId: c.id });
      expect(t.dpr).toBe(deviceScaleFactor);
      expect(t.backingWidth).toBe(Math.round(t.width * deviceScaleFactor));
      expect(t.backingHeight).toBe(Math.round(t.height * deviceScaleFactor));
      const m = model(c, {}, t.width);
      const head = Number.parseFloat(t.tokens['--sw-track-head']);
      const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
      const tickY = Math.round((head + wellH + 3) * deviceScaleFactor);
      const k = m.ticks.find((k) => k.x > 100 && Math.abs(k.x - m.playhead) > 10)!;
      const x0 = Math.round(k.x * deviceScaleFactor) - 5;
      const strip = await row(page, tickY, x0, 11);
      expectLineAt(litColumns(strip, x0, (p) => p[3] > 0), 1, k.x, deviceScaleFactor, `tick ${k.label}`);
      // The 2 px playhead covers exactly two CSS pixels' worth of device columns.
      const y = Math.round((head + 6) * deviceScaleFactor);
      const want = colour(t.tokens['--sw-playhead']);
      const px0 = Math.round(m.playhead * deviceScaleFactor) - 8;
      const around = await row(page, y, px0, 16);
      expectLineAt(litColumns(around, px0, near(want)), 2 * deviceScaleFactor, m.playhead, deviceScaleFactor, 'playhead');
    });
  });
}

test('keeps the touch knob and its ring inside the canvas: clear top row, the ring just below it', async ({ page }) => {
  const c = labCase('normal');
  const t = await open(page, { caseId: c.id, pointer: 'touch' });
  expect(t.tokens['--sw-playhead-knob']).toBe('16px');
  const m = model(c, { pointer: 'touch' }, t.width);
  // The 2 px playhead covers two CSS pixels' worth of device columns centred on the model's x; the knob is centred
  // on the line.
  const lineStart = Math.round(m.playhead * t.dpr - t.dpr);
  const centre = lineStart + t.dpr;
  // The top row shows the stage's background through the canvas (WebKit's anti-aliasing leaves an alpha of a few
  // 255ths there, which changes the colour seen by less than a level).
  const background = colour(t.tokens['--sw-chrome']);
  const top = await row(page, 0, centre - 3 * t.dpr, 6 * t.dpr);
  top.forEach((p, i) => expectColour(over(p, background), background, `top row, ${i - 3 * t.dpr} device px from the knob's centre`));
  // Just below: the ring, half black over the white knob.
  const ringRow = Math.ceil(0.5 * t.dpr);
  const [ring] = await pixels(page, [[centre, ringRow]]);
  expectColour(ring, over(colour(t.tokens['--sw-playhead-ring']), colour(t.tokens['--sw-playhead'])), 'ring', 10);
});

test('draws the bottom edge of recorded and of sub-only footage in their token colours', async ({ page }) => {
  const c = labCase('sub-only');
  const t = await open(page, { caseId: c.id });
  const m = model(c, {}, t.width);
  const tok = (n: string) => colour(t.tokens[n]);
  const well = tok('--sw-well');
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
  const bottom = Math.round((head + wellH) * t.dpr);
  const edge = Math.round(Number.parseFloat(t.tokens['--sw-track-edge']) * t.dpr);
  const avoid = [m.playhead, ...m.ticks.filter((k) => k.isMidnight).map((k) => k.x)];
  for (const [name, regions, band, edgeName] of [
    ['recorded', m.layout.recorded, '--sw-coverage', '--sw-coverage-edge'],
    ['sub-only', m.layout.subOnly, '--sw-coverage-sub', '--sw-coverage-sub-edge'],
  ] as const) {
    const x = inside(regions, m.view, avoid);
    expect(x, name).not.toBeNull();
    const col = Math.floor(x! * t.dpr);
    const fill = over(tok(band), well);
    // The edge band's top row (its bottom row carries the well's rim), and the row above the band.
    const [inEdge, aboveEdge] = await pixels(page, [[col, bottom - edge], [col, bottom - edge - 1]]);
    expectColour(inEdge, over(tok(edgeName), fill), `${name}: bottom edge`);
    expectColour(aboveEdge, fill, `${name}: just above the bottom edge`);
  }
});

test("draws a gap's dashed baseline, its dashes counted from the gap's true start", async ({ page }) => {
  const c = labCase('normal');
  const t = await open(page, { caseId: c.id });
  const m = model(c, {}, t.width);
  const well = colour(t.tokens['--sw-well']);
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
  const dash = Number.parseFloat(t.tokens['--sw-track-dash']);
  const space = Number.parseFloat(t.tokens['--sw-track-dash-gap']);
  const period = dash + space;
  const baseline = Math.round((head + wellH - Number.parseFloat(t.tokens['--sw-1'])) * t.dpr);
  const lineColour = over(colour(t.tokens['--sw-gap-line']), well);
  const g = m.layout.gaps.find((g) => g.label === 'No recording · 15m')!;
  const origin = timeToX(m.view, g.fullStartUs);
  let checked = 0;
  for (let k = Math.ceil((Math.max(g.x1, 0) - origin) / period); origin + (k + 1) * period <= Math.min(g.x2, t.width); k++) {
    const a = origin + k * period;
    if (a + period > m.playhead - 6 && a < m.playhead + 6) continue;
    const [onDash, between, above] = await pixels(page, [
      [Math.floor((a + dash / 2) * t.dpr), baseline],
      [Math.floor((a + dash + space / 2) * t.dpr), baseline],
      [Math.floor((a + dash / 2) * t.dpr), baseline - 1],
    ]);
    expectColour(onDash, lineColour, `dash ${k} at x=${a.toFixed(1)}`);
    expectColour(between, well, `between dashes ${k}`);
    expectColour(above, well, `above dash ${k}`);
    checked++;
  }
  expect(checked).toBeGreaterThan(30);
});

test('draws the mouse knob centred in the head in the playhead colour, with its ring at its edge', async ({ page }) => {
  const c = labCase('normal');
  const t = await open(page, { caseId: c.id });
  const m = model(c, {}, t.width);
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const radius = (Number.parseFloat(t.tokens['--sw-playhead-knob']) / 2) * t.dpr;
  const cy = (head / 2) * t.dpr;
  const cx = Math.round(m.playhead * t.dpr - t.dpr) + t.dpr;
  const fill = colour(t.tokens['--sw-playhead']);
  const background = colour(t.tokens['--sw-chrome']);
  const [knob, ring, outside, above] = await pixels(page, [
    [cx + Math.round(radius / 2), Math.floor(cy)],
    [cx, Math.round(cy - radius)],
    [cx + Math.round(radius) + 2 * t.dpr, Math.floor(cy)],
    [cx, Math.round(cy - radius) - 1],
  ]);
  expectColour(knob, fill, 'inside the knob');
  // The ring's row is the knob's top row, which WebKit's anti-aliasing leaves a little short of opaque: compared as seen
  // over the stage's background.
  expectColour(over(ring, background), over(colour(t.tokens['--sw-playhead-ring']), fill), 'the ring at the top of the knob', 10);
  expectColour(over(outside, background), background, 'beside the knob');
  expectColour(over(above, background), background, 'above the knob');
});

for (const playheadAt of [0, 1]) {
  test(`puts the moving model's playhead on the model's column at the ${playheadAt ? 'right' : 'left'} end of its travel`, async ({ page }) => {
    const c = labCase('normal');
    const t = await open(page, { caseId: c.id, model: 'moving', playheadAt });
    const m = model(c, { model: 'moving', playheadAt }, t.width);
    expect(m.view.model).toBe('moving');
    expect(m.playhead).toBeCloseTo(playheadAt * t.width, 6);
    const head = Number.parseFloat(t.tokens['--sw-track-head']);
    const y = Math.round((head + 6) * t.dpr);
    const x0 = playheadAt ? t.backingWidth - 8 * t.dpr : 0;
    const lit = litColumns(await row(page, y, x0, 8 * t.dpr), x0, near(colour(t.tokens['--sw-playhead'])));
    // 2 px centred on x: at an end of the track, only the half on the track's side shows.
    const centre = Math.round(m.playhead * t.dpr);
    expect(lit).toEqual(range(Math.max(0, centre - t.dpr), Math.min(t.backingWidth, centre + t.dpr)));
    expect(lit).toHaveLength(t.dpr);
  });
}

test('makes the well 36 px high with a mouse and 52 px on touch', async ({ page }) => {
  const c = labCase('normal');
  for (const [pointer, wellPx] of [['mouse', 36], ['touch', 52]] as const) {
    const t = await open(page, { caseId: c.id, pointer });
    const m = model(c, { pointer }, t.width);
    // A column midway between two ticks past the playhead, clear of tick lines, labels and the knob.
    const xs = m.ticks.filter((k) => !k.isMidnight).map((k) => k.x).filter((x) => x > m.playhead + 20);
    const x = (xs[0] + xs[1]) / 2;
    const alphas = await page.evaluate(([col, height]) => {
      const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
      const d = canvas.getContext('2d')!.getImageData(col, 0, 1, height).data;
      return Array.from({ length: height }, (_, i) => d[i * 4 + 3]);
    }, [Math.floor(x * t.dpr), t.backingHeight] as const);
    const opaque = alphas.flatMap((a, i) => (a === 255 ? [i] : []));
    const head = Number.parseFloat(t.tokens['--sw-track-head']);
    expect(opaque, pointer).toEqual(range(Math.round(head * t.dpr), Math.round((head + wellPx) * t.dpr)));
  }
});

test('labels an open gap without a length, where a closed gap of the same width shows its length', async ({ page }) => {
  const c = labCase('open-gap');
  const t = await open(page, { caseId: c.id });
  const m = model(c, {}, t.width);
  const [openGap, closedGap] = m.layout.gaps;
  expect([openGap.openStart, closedGap.openStart, closedGap.openEnd]).toEqual([true, false, false]);
  expect(Math.abs(openGap.x2 - openGap.x1 - (closedGap.x2 - closedGap.x1))).toBeLessThan(1);
  const well = colour(t.tokens['--sw-well']);
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const middle = head + Number.parseFloat(t.tokens['--sw-track-well']) / 2;
  /** The width, in CSS pixels, of what is written across the middle of a gap. */
  const inkWidth = async (g: { x1: number; x2: number }) => {
    const x0 = Math.ceil(Math.max(g.x1, 0) * t.dpr) + 2;
    const w = Math.floor(Math.min(g.x2, t.width) * t.dpr) - 2 - x0;
    let lo = Infinity;
    let hi = -Infinity;
    for (let y = Math.round((middle - 6) * t.dpr); y < Math.round((middle + 6) * t.dpr); y++) {
      (await row(page, y, x0, w)).forEach((p, i) => {
        if (p.some((v, j) => Math.abs(v - well[j]) > 8)) {
          lo = Math.min(lo, i);
          hi = Math.max(hi, i);
        }
      });
    }
    return hi >= lo ? (hi - lo + 1) / t.dpr : 0;
  };
  const openInk = await inkWidth(openGap);
  const closedInk = await inkWidth(closedGap);
  // "No recording" on the open gap; "No recording · 20m", longer by its length, on the closed one.
  expect(openInk).toBeGreaterThan(40);
  expect(closedInk).toBeGreaterThan(openInk + 15);
});

test('shows a new case and span on a track already on the page, without loading the page again', async ({ page }) => {
  await open(page, { caseId: 'normal' });
  await page.evaluate(() => {
    (window as Window & { swSamePage?: boolean }).swSamePage = true;
  });
  const before = await draws(page);
  const spanUs = 2 * HOUR_US;
  await page.selectOption('select[name="case"]', 'sub-only');
  await page.selectOption('select[name="span"]', String(spanUs));
  // The two changes may land in one frame and one draw.
  await page.waitForFunction((n) => (window as Window & { swTrackLab?: { draws: number } }).swTrackLab!.draws > n, before);
  await page.waitForTimeout(200);
  expect(await page.evaluate(() => (window as Window & { swSamePage?: boolean }).swSamePage)).toBe(true);
  const c = labCase('sub-only');
  const t = await measure(page);
  const m = model(c, { spanUs }, t.width);
  const tok = (n: string) => colour(t.tokens[n]);
  const well = tok('--sw-well');
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
  const y = Math.round((head + 6) * t.dpr);
  const avoid = [m.playhead, ...m.ticks.filter((k) => k.isMidnight).map((k) => k.x)];
  for (const [name, regions, band] of [
    ['recorded', m.layout.recorded, '--sw-coverage'],
    ['sub-only', m.layout.subOnly, '--sw-coverage-sub'],
  ] as const) {
    const x = inside(regions, m.view, avoid);
    expect(x, name).not.toBeNull();
    const [got] = await pixels(page, [[Math.floor(x! * t.dpr), y]]);
    expectColour(got, over(tok(band), well), `${name} after the change`);
  }
  const tickY = Math.round((head + wellH + Number.parseFloat(t.tokens['--sw-1']) + 1) * t.dpr);
  const ticks = m.ticks.filter((k) => !k.isMidnight && k.x > 8 && k.x < t.width - 8 && Math.abs(k.x - m.playhead) > 6);
  expect(ticks.length).toBeGreaterThan(3);
  for (const k of ticks) {
    const x0 = Math.floor(k.x * t.dpr) - 4;
    expectLineAt(litColumns(await row(page, tickY, x0, 9), x0, (p) => p[3] > 0), hairline(t.dpr), k.x, t.dpr, `tick ${k.label} at 2 h`);
  }
});

test('gives the row 72 px with a mouse and 92 px on touch', async ({ page }) => {
  for (const [pointer, height] of [['mouse', 72], ['touch', 92]] as const) {
    const t = await open(page, { caseId: 'live', pointer });
    expect(t.height, pointer).toBe(height);
    expect(t.tokens['--sw-track-hit'], pointer).toBe(`${height}px`);
    expect(t.backingHeight, pointer).toBe(height * t.dpr);
  }
});

test('redraws at the new width when the page goes from 1440 to 390 px, without stretching the picture', async ({ page }) => {
  const c = labCase('normal');
  const wide = await open(page, { caseId: c.id });
  const before = await draws(page);
  await page.setViewportSize({ width: 390, height: 700 });
  await page.waitForFunction((w) => (window as Window & { swTrackLab?: { width: number } }).swTrackLab!.width < w, wide.width);
  const t = await measure(page);
  expect(await draws(page)).toBeGreaterThan(before);
  expect(t.width).toBe(358);
  expect(t.backingWidth).toBe(Math.round(358 * t.dpr));
  const m = model(c, {}, t.width);
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const y = Math.round((head + 6) * t.dpr);
  // The playhead is where the model puts it at the new width, and 2 px wide, not stretched.
  const want = colour(t.tokens['--sw-playhead']);
  const px0 = Math.round(m.playhead * t.dpr) - 8;
  const around = await row(page, y, px0, 16);
  expectLineAt(litColumns(around, px0, near(want)), 2 * t.dpr, m.playhead, t.dpr, 'playhead');
  // A tick sits at the model's x for the new width.
  const wellH = Number.parseFloat(t.tokens['--sw-track-well']);
  const k = m.ticks.find((k) => k.x > 10 && k.x < t.width - 10 && Math.abs(k.x - m.playhead) > 6)!;
  const x0 = Math.floor(k.x * t.dpr) - 3;
  const strip = await row(page, Math.round((head + wellH + 3) * t.dpr), x0, 7);
  expectLineAt(litColumns(strip, x0, (p) => p[3] > 0), hairline(t.dpr), k.x, t.dpr, `tick ${k.label}`);
});

/** Checks the normal case's picture is on the canvas: a footage pixel and the playhead, at the model's positions. */
async function expectNormalPicture(page: Page): Promise<void> {
  const c = labCase('normal');
  const t = await measure(page);
  const m = model(c, {}, t.width);
  const tok = (n: string) => colour(t.tokens[n]);
  const head = Number.parseFloat(t.tokens['--sw-track-head']);
  const y = Math.round((head + 6) * t.dpr);
  const x = inside(m.layout.recorded, m.view, [m.playhead]);
  expect(x).not.toBeNull();
  const [footage] = await pixels(page, [[Math.floor(x! * t.dpr), y]]);
  expectColour(footage, over(tok('--sw-coverage'), tok('--sw-well')), 'footage');
  const [ph] = await pixels(page, [[Math.round(m.playhead * t.dpr), y]]);
  expectColour(ph, tok('--sw-playhead'), 'playhead', 1);
}

const canvasWidth = (page: Page) => page.evaluate(() => (document.querySelector('.sw-track canvas') as HTMLCanvasElement).width);

test('draws again after the track is hidden with display: none and shown at the same size', async ({ page }) => {
  const t = await open(page, { caseId: 'normal' });
  await page.evaluate(() => { (document.querySelector('.stage') as HTMLElement).hidden = true; });
  await expect.poll(() => canvasWidth(page)).toBe(1);
  await page.evaluate(() => { (document.querySelector('.stage') as HTMLElement).hidden = false; });
  await expect.poll(() => canvasWidth(page)).toBe(t.backingWidth);
  await page.waitForTimeout(100);
  await expectNormalPicture(page);
});

test('draws again after a hidden tab is resized away and back to its first width', async ({ page }) => {
  const t = await open(page, { caseId: 'normal' });
  const setHidden = (hidden: boolean) =>
    page.evaluate((h) => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (h ? 'hidden' : 'visible') });
      document.dispatchEvent(new Event('visibilitychange'));
    }, hidden);
  await setHidden(true);
  await page.setViewportSize({ width: 390, height: 700 });
  await expect.poll(() => canvasWidth(page)).toBe(Math.round(358 * t.dpr));
  await page.setViewportSize({ width: 1440, height: 700 });
  await expect.poll(() => canvasWidth(page)).toBe(t.backingWidth);
  await setHidden(false);
  await page.waitForTimeout(100);
  await expectNormalPicture(page);
});

test('draws nothing while idle for two seconds', async ({ page }) => {
  await open(page, { caseId: 'normal' });
  await page.waitForTimeout(300);
  const before = await draws(page);
  await page.waitForTimeout(2_000);
  expect(await draws(page)).toBe(before);
});

for (const [spanUs, label] of [[DAY_US, '24 h'], [5 * MIN_US, '5 min']] as const) {
  test(`while live at ${label} draws no more often than its picture moves half a device pixel`, async ({ page }) => {
    const t = await open(page, { caseId: 'busy', spanUs, clock: 'running' });
    await page.waitForTimeout(300);
    const before = await draws(page);
    await page.waitForTimeout(2_000);
    const n = (await draws(page)) - before;
    const allowed = Math.ceil(2_000 / motionWakeDelayMs(spanUs, t.width, t.dpr)) + 2;
    console.log(`live at ${label}, ${t.width} px, ${t.dpr}×: ${n} draws in 2 s (allowed ${allowed})`);
    expect(n).toBeLessThanOrEqual(spanUs === DAY_US ? 3 : allowed);
    if (spanUs !== DAY_US) expect(n).toBeGreaterThan(0);
  });
}

/** Draws and changes of now in the lab, read together. */
const counters = (page: Page) =>
  page.evaluate(() => {
    const lab = (window as Window & { swTrackLab?: { draws: number; nowUs: number; nowChanges: number } }).swTrackLab!;
    return { draws: lab.draws, nowUs: lab.nowUs, nowChanges: lab.nowChanges };
  });

// The fast clock hands the track a new now every 50 ms whatever the span, so only the track's own rule holds the draws
// back: each draw needs the picture to have moved half a device pixel since the last one, so in a stretch where now
// advanced by A the track can draw at most A / (the time for half a device pixel) + 1 times.
for (const [spanUs, label] of [[DAY_US, '24 h'], [5 * MIN_US, '5 min']] as const) {
  test(`with now changing 20 times a second at ${label}, draws only as often as its picture moves half a device pixel`, async ({ page }) => {
    const t = await open(page, { caseId: 'busy', spanUs, clock: 'fast' });
    await page.waitForTimeout(300);
    const a = await counters(page);
    await page.waitForTimeout(2_000);
    const b = await counters(page);
    const n = b.draws - a.draws;
    const halfPxUs = motionWakeDelayMs(spanUs, t.width, t.dpr) * 1_000;
    const allowed = Math.floor((b.nowUs - a.nowUs) / halfPxUs) + 1;
    console.log(`fast clock at ${label}, ${t.width} px, ${t.dpr}×: ${b.nowChanges - a.nowChanges} changes of now, ${n} draws in 2 s (allowed ${allowed})`);
    expect(b.nowChanges - a.nowChanges).toBeGreaterThanOrEqual(30);
    if (spanUs === DAY_US) {
      expect(n).toBeLessThanOrEqual(1);
    } else {
      expect(n).toBeLessThanOrEqual(allowed);
      expect(n).toBeGreaterThanOrEqual(1);
    }
  });
}

test('draws nothing in two seconds of now changing 20 times a second, with a 5 min view paused 10 h back', async ({ page }) => {
  await open(page, { caseId: 'paused-back', clock: 'fast' });
  await page.waitForTimeout(300);
  const a = await counters(page);
  await page.waitForTimeout(2_000);
  const b = await counters(page);
  expect(b.nowChanges - a.nowChanges).toBeGreaterThanOrEqual(30);
  expect(b.draws - a.draws).toBe(0);
});

test('animates the loading hatch, and holds it still under prefers-reduced-motion', async ({ page }) => {
  const c = labCase('midnight');
  const hatchRow = async (t: Track) => {
    const m = model(c, {}, t.width);
    const s = m.loading[0];
    const head = Number.parseFloat(t.tokens['--sw-track-head']);
    return row(page, Math.round((head + 10) * t.dpr), Math.round((Math.max(s.x1, 0) + 10) * t.dpr), Math.round(40 * t.dpr));
  };
  let t = await open(page, { caseId: c.id });
  await page.waitForTimeout(200);
  let before = await draws(page);
  const a = await hatchRow(t);
  await page.waitForTimeout(1_000);
  expect(await draws(page)).toBeGreaterThan(before + 5);
  expect(await hatchRow(t)).not.toEqual(a);

  await page.emulateMedia({ reducedMotion: 'reduce' });
  t = await open(page, { caseId: c.id });
  await page.waitForTimeout(200);
  before = await draws(page);
  const b = await hatchRow(t);
  await page.waitForTimeout(1_000);
  expect(await draws(page)).toBe(before);
  expect(await hatchRow(t)).toEqual(b);
});

test('draws nothing in a hidden tab, and catches up when it is shown again', async ({ page }) => {
  // The midnight case keeps redrawing while visible: the hatch of yesterday, still loading, moves.
  await open(page, { caseId: 'midnight', clock: 'running' });
  const setHidden = (hidden: boolean) =>
    page.evaluate((h) => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (h ? 'hidden' : 'visible') });
      document.dispatchEvent(new Event('visibilitychange'));
    }, hidden);
  await setHidden(true);
  await page.waitForTimeout(200);
  const before = await draws(page);
  await page.waitForTimeout(1_500);
  expect(await draws(page)).toBe(before);
  await setHidden(false);
  await page.waitForFunction((n) => (window as Window & { swTrackLab?: { draws: number } }).swTrackLab!.draws > n + 5, before);
});

test('names the canvas and says what it shows for a screen reader', async ({ page }) => {
  await open(page, { caseId: 'live' });
  const picture = page.getByRole('img', { name: 'Timeline' });
  await expect(picture).toBeVisible();
  await expect(picture).toHaveAccessibleDescription('Showing 14:15 to 15:15 today. Playhead at 15:00, live: recorded footage there.');
  await open(page, { caseId: 'normal' });
  await expect(page.getByRole('img', { name: 'Timeline' })).toHaveAccessibleDescription(
    'Showing 11:15 to 12:15 today. Playhead at 12:00: no recording there.',
  );
});

test('measures the cost of a draw on a busy day and the draws a second while live', async ({ page, browserName }) => {
  const results: string[] = [];
  for (const [spanUs, label] of [[5 * MIN_US, '5 min'], [HOUR_US, '1 h'], [DAY_US, '24 h']] as const) {
    const t = await open(page, { caseId: 'busy', spanUs });
    // performance.now() is coarse (0.1 ms in Chrome, 1 ms in WebKit without cross-origin isolation), so the mean
    // over a timed batch of 200 draws is measured too.
    const { times: all, batchMs } = await page.evaluate(() => {
      const lab = (window as Window & { swTrackLab?: { redraw(n: number): number[] } }).swTrackLab!;
      const times = lab.redraw(80);
      const began = performance.now();
      lab.redraw(200);
      return { times, batchMs: (performance.now() - began) / 200 };
    });
    const times = all.slice(10);
    times.sort((x, y) => x - y);
    const median = times[Math.floor(times.length / 2)];
    const worst = times[times.length - 1];
    await open(page, { caseId: 'busy', spanUs, clock: 'running' });
    await page.waitForTimeout(300);
    const before = await draws(page);
    await page.waitForTimeout(3_000);
    const perSecond = ((await draws(page)) - before) / 3;
    results.push(`${browserName} busy ${label} at ${t.width} px ${t.dpr}×: draw median ${median.toFixed(3)} ms, worst ${worst.toFixed(3)} ms, mean of 200 ${batchMs.toFixed(3)} ms; live ${perSecond.toFixed(2)} draws/s`);
    expect(median).toBeLessThan(16);
  }
  console.log(results.join('\n'));
  test.info().annotations.push({ type: 'cost', description: results.join(' | ') });
});

test('saves a picture of every case at 1440 px with a mouse and 390 px on touch', async ({ page, browserName }) => {
  const dir = process.env.SW_TRACK_SHOTS;
  test.skip(!dir, 'set SW_TRACK_SHOTS to a directory to save the pictures');
  await mkdir(dir!, { recursive: true });
  for (const c of LAB_CASES) {
    for (const [width, pointer] of [[1440, 'mouse'], [390, 'touch']] as const) {
      await open(page, { caseId: c.id, pointer }, width);
      // Playwright's WebKit screenshot adds a style element of its own, which the content policy refuses. Those
      // refusals, logged during the screenshot call and nowhere else, are the harness's, not the page's; Chrome's
      // screenshots add none, so nothing is filtered there.
      const kept = problems.length;
      await page.screenshot({ path: join(dir!, `${browserName}-${c.id}-${width}-${pointer}.png`) });
      await page.waitForTimeout(50);
      if (browserName === 'webkit') {
        const added = problems.splice(kept);
        problems.push(...added.filter((p) => !/style-src|Refused to apply a stylesheet/.test(p)));
      }
    }
  }
});
