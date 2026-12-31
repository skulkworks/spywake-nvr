import { expect, test, type CDPSession, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { previewCardAt, type CardInteraction } from '../../src/ui/timeline/card';
import { prepareCoverageHistory, type CoverageHistory } from '../../src/ui/timeline/coverage';
import type { TimelineView } from '../../src/ui/timeline/view';
import {
  DEFAULT_LAB_SETTINGS,
  formatCardLabExtras,
  formatLabHashWith,
  labCase,
  type CardLabExtras,
  type LabSettings,
} from '../../src/ui/timeline/lab/cases';
import { GALLERY, LONGEST_HEADLINE } from '../../src/ui/timeline/lab/gallery';

// The preview card over the timeline track, on the lab page at /#timeline-lab served by the fixture
// server under the real content policy. No test here saves a screenshot, a video or a trace picture.


let fixture: RecorderFixture;
const problems: string[] = [];

test.beforeAll(async () => {
  fixture = await RecorderFixture.start(0);
});

test.afterAll(async () => {
  await fixture?.close();
});

test.beforeEach(async ({ context, page }) => {
  // The configuration keeps a failed test's trace without screenshots or page snapshots, so no picture is ever saved.
  // Nothing is set here with test.use: its trace, screenshot and video options belong to the worker, and a spec that
  // changed them would run in a worker of its own, with another Chrome launch, and cut the run's net log in pieces.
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

// Mouse input is real browser input (Playwright's mouse) in both browsers. Touch is real in Chrome (the DevTools
// protocol's touch events); WebKit cannot drive a touch screen from a test, so there a finger's and a pen's hover are
// dispatched pointer events. The test that the card takes no pointer events moves the card down over the track with an
// animation of its own, since the card is drawn above the track and never over it.

type HoverLog = Array<{ hover: { x: number; timeUs: number } | null; at: number }>;
type LabWindow = Window & {
  swTrackLab?: {
    draws: number;
    scenes: number;
    sceneMs: number[];
    repaintMs: number[];
    redraw(count: number): number[];
    setMounted(on: boolean): void;
    width: number;
    view: TimelineView;
    live: boolean;
    busy: boolean;
    commits: number;
    lives: number;
    reports: Array<{ kind: string }>;
    hovers: HoverLog;
    nowUs: number;
    pictures: Array<{ frameTimeUs: number | null; up: boolean; size: string; at: number }>;
    pictureSizes: string[];
    cancel(): void;
  };
  swCardLog?: Array<{ up: boolean; at: number }>;
  swMoves?: number[];
};

async function openLab(page: Page, settings: Partial<LabSettings> = {}, card: Partial<CardLabExtras> = {}, viewport = { width: 1440, height: 900 }) {
  await page.setViewportSize(viewport);
  const s = { ...DEFAULT_LAB_SETTINGS, ...settings };
  await page.goto('about:blank');
  await page.goto(
    fixture.origin + '/' + formatLabHashWith(s, { gestures: true, tall: false, wide: false }) + formatCardLabExtras({ compact: false, gallery: false, ...card }),
  );
  await page.waitForFunction(() => {
    const lab = (window as LabWindow).swTrackLab;
    return !!lab && lab.draws > 0 && lab.width > 0;
  });
}

/**
 * The parts of a card with the same box whatever it shows: the picture, row 1, its label and time, row 2. The icons and
 * the detail in row 2 are as wide as what they show, the detail beside the icons.
 */
const PARTS = ['picture', 'row1', 'label', 'time', 'row2'] as const;

/** The design table, as x,y,w,h from the card's corner, for each size. */
const LAYOUT = {
  normal: { size: '184×150', inner: '6,6,172,97 | 6,108,172,18 | 20,109,94,16 | 120,109,58,16 | 6,128,172,16' },
  compact: { size: '156×134', inner: '6,6,144,81 | 6,92,144,18 | 6,93,102,16 | 114,93,36,16 | 6,112,144,16' },
};

test.describe('the gallery', () => {
  for (const size of ['normal', 'compact'] as const) {
    test(`every state's ${size} card has the same boxes, and no text wraps`, async ({ page }) => {
      await openLab(page, {}, { gallery: true, compact: size === 'compact' });
      await expect(page.locator('[data-gallery-entry]')).toHaveCount(GALLERY.length);
      const cards = await page.evaluate((parts) => {
        const round = (v: number) => Math.round(v * 100) / 100;
        return [...document.querySelectorAll('[data-gallery-entry]')].map((fig) => {
          const card = fig.querySelector('.sw-card')!;
          const r = card.getBoundingClientRect();
          const rel = (part: string) => {
            const q = card.querySelector(`[data-part="${part}"]`)!.getBoundingClientRect();
            return [q.left - r.left, q.top - r.top, q.width, q.height].map(round).join(',');
          };
          // Every text in the card, with how many lines it takes and whether it is cut.
          const texts = [...card.querySelectorAll('[data-part="label"], [data-part="time"], [data-part="detail"], .message, .count')]
            .filter((el) => getComputedStyle(el).display !== 'none')
            .map((el) => {
              const range = document.createRange();
              range.selectNodeContents(el);
              const lines = new Set([...range.getClientRects()].map((q) => Math.round(q.top))).size;
              const style = getComputedStyle(el);
              return {
                part: (el as HTMLElement).dataset.part ?? el.className,
                text: el.textContent ?? '',
                lines,
                height: (el as HTMLElement).clientHeight,
                cut: (el as HTMLElement).scrollWidth > (el as HTMLElement).clientWidth,
                ellipsis: style.textOverflow === 'ellipsis' && style.whiteSpace === 'nowrap' && style.overflow === 'hidden',
              };
            });
          return {
            id: (fig as HTMLElement).dataset.galleryEntry!,
            size: `${round(r.width)}×${round(r.height)}`,
            inner: parts.map(rel).join(' | '),
            texts,
            ariaHidden: card.getAttribute('aria-hidden'),
            pointerEvents: getComputedStyle(card).pointerEvents,
          };
        });
      }, [...PARTS]);

      expect(cards.length).toBe(GALLERY.length);
      for (const c of cards) {
        expect(c.size, c.id).toBe(LAYOUT[size].size);
        expect(c.inner, c.id).toBe(LAYOUT[size].inner);
        expect(c.ariaHidden, c.id).toBe('true');
        expect(c.pointerEvents, c.id).toBe('none');
        for (const t of c.texts) {
          expect(t.lines, `${c.id} ${t.part} "${t.text}"`).toBeLessThanOrEqual(1);
          expect(t.ellipsis, `${c.id} ${t.part}`).toBe(true);
        }
        // An empty line keeps its height.
        for (const t of c.texts.filter((t) => ['label', 'time', 'detail'].includes(t.part))) expect(t.height, `${c.id} ${t.part}`).toBe(16);
      }
      // The time is never cut short, in any state.
      for (const c of cards) for (const t of c.texts.filter((t) => t.part === 'time')) expect(t.cut, `${c.id} time "${t.text}"`).toBe(false);
      // The longest headline is cut, with an ellipsis, in both cards that carry it.
      const cut = cards.flatMap((c) => c.texts.filter((t) => t.text === LONGEST_HEADLINE).map((t) => t.cut));
      expect(cut).toEqual([true, true]);
      // An empty detail is among them, and keeps its height (checked above).
      expect(cards.some((c) => c.texts.some((t) => t.part === 'detail' && t.text === ''))).toBe(true);
    });
  }

  test('draws up to three class icons at 14 px at the left of row 2, the words beside them', async ({ page }) => {
    await openLab(page, {}, { gallery: true });
    const rows = await page.evaluate(() =>
      [...document.querySelectorAll('[data-gallery-entry]')].map((fig) => {
        const row = fig.querySelector('[data-part="row2"]')!.getBoundingClientRect();
        const detail = fig.querySelector('[data-part="detail"]')!;
        const icons = [...fig.querySelectorAll('[data-part="icons"] svg')].filter((i) => i.getClientRects().length > 0 && i.getBoundingClientRect().top < row.bottom);
        return {
          id: (fig as HTMLElement).dataset.galleryEntry!,
          shown: icons.map((i) => i.getAttribute('data-cls')),
          sizes: [...new Set(icons.map((i) => `${i.getBoundingClientRect().width}×${i.getBoundingClientRect().height}`))],
          lefts: icons.map((i) => i.getBoundingClientRect().left - row.left),
          words: detail.textContent ? detail.getBoundingClientRect().left - row.left : null,
        };
      }),
    );
    for (const s of rows) {
      expect(s.sizes, s.id).toEqual(s.shown.length ? ['14×14'] : []);
      expect(s.lefts, s.id).toEqual([0, 17, 34].slice(0, s.shown.length));
      const beside = s.shown.length ? s.shown.length * 17 + 3 : 0;
      // An icon there is no room for leaves less than its own room open.
      if (s.id === 'cluster') expect(s.words! - beside).toBeLessThan(17);
      else if (s.words !== null) expect(s.words, s.id).toBeCloseTo(beside, 0);
    }
    expect(rows.find((s) => s.id === 'event-drag')!.shown).toEqual(['person', 'vehicle', 'animal']);
    expect(rows.find((s) => s.id === 'event-motion')!.shown).toEqual(['motion']);
    expect(rows.find((s) => s.id === 'recorded')!.shown).toEqual([]);
  });

  for (const size of ['normal', 'compact'] as const) {
    test(`no word is cut off in the ${size} card of any class of event or of a cluster, in 24-hour and in 12-hour time`, async ({ page }) => {
      await openLab(page, {}, { gallery: true, compact: size === 'compact' });
      for (const clock of ['24h', '12h']) {
        const texts = await page.evaluate((clock) => [...document.querySelectorAll<HTMLElement>('[data-gallery-entry^="event-"], [data-gallery-entry^="cluster"]')].flatMap((fig) => {
          const card = fig.querySelector<HTMLElement>('.sw-card')!;
          if (clock === '12h') {
            // The longest time there is, laid out as the server's 12-hour setting has it.
            card.dataset.timeFormat = '12h';
            const at = card.querySelector('[data-part="time"]')!;
            const seconds = at.querySelector('.seconds')!;
            if (seconds.textContent) seconds.textContent = ':48';
            at.replaceChildren('10:58', seconds, '\u00a0PM');
          }
          return [...card.querySelectorAll<HTMLElement>('[data-part="label"], [data-part="time"], [data-part="detail"]')].map((el) => ({
            what: `${clock} ${fig.dataset.galleryEntry} ${el.dataset.part} "${el.textContent}"`, text: el.textContent ?? '', cut: el.scrollWidth > el.clientWidth,
          }));
        }), clock);
        expect(texts.length).toBeGreaterThan(50);
        expect(texts.filter((t) => t.cut && t.text !== LONGEST_HEADLINE).map((t) => t.what)).toEqual([]);
      }
    });
  }

  test('shows what the model says in the picture slot: a message, a spinner, a count or the drawn frame', async ({ page }) => {
    await openLab(page, {}, { gallery: true });
    const pictures = await page.evaluate(() =>
      Object.fromEntries(
        [...document.querySelectorAll('[data-gallery-entry]')].map((fig) => {
          const pic = fig.querySelector('[data-part="picture"]')!;
          // What is seen: the frame stays laid out under a message, a count or a spinner, only not visible.
          const visible = [...pic.children].filter((el) => getComputedStyle(el).display !== 'none' && getComputedStyle(el).visibility !== 'hidden');
          return [(fig as HTMLElement).dataset.galleryEntry!, visible.map((el) => `${el.getAttribute('class')?.split(' ')[0]}:${el.textContent?.trim() ?? ''}`)];
        }),
      ),
    );
    // The frame and what the snippet draws in it keep the slot's size in every entry, whatever the slot shows.
    const frames = await page.evaluate(() => [
      ...new Set(
        [...document.querySelectorAll('[data-gallery-entry] [data-part="picture"] > .frame, [data-gallery-entry] .lab-picture')].map((el) => {
          const r = el.getBoundingClientRect();
          return `${r.width}×${r.height}`;
        }),
      ),
    ]);
    expect(frames).toEqual(['172×97']);
    expect(pictures['gap']).toEqual(['message:No recording']);
    expect(pictures['future']).toEqual(['message:Not yet']);
    expect(pictures['before-oldest']).toEqual(['message:Before the oldest recording']);
    expect(pictures['no-footage']).toEqual(['message:Nothing recorded']);
    expect(pictures['loading']).toEqual(['spinner:']);
    // A pill of several classes has the first one's icon there.
    expect(pictures['cluster'][0]).toBe('behind:');
    expect(pictures['recorded']).toEqual(['frame:11:43:15']);
    // An event has its class's icon behind the picture, seen while there is none.
    expect(pictures['event-drag'][0]).toBe('behind:');
    expect(await page.locator('[data-gallery-entry="event-drag"] [data-part="behind"] svg').getAttribute('data-cls')).toBe('person');
    // The live edge's frame is now's.
    expect(pictures['live']).toEqual(['frame:15:00:00']);
  });
});

// ---------------------------------------------------------------------------------------------------------------
// The card over the track.

interface Geo {
  left: number;
  top: number;
  width: number;
  height: number;
  dpr: number;
  /** A row in the middle of the well, in page coordinates. */
  y: number;
}

async function geo(page: Page): Promise<Geo> {
  const g = await page.evaluate(() => {
    const r = document.querySelector('.sw-gestures')!.getBoundingClientRect();
    return { left: r.left, top: r.top, width: r.width, height: r.height, dpr: window.devicePixelRatio };
  });
  return { ...g, y: g.top + 38 };
}

interface CardRead {
  up: boolean;
  state: string;
  interaction: string;
  timeUs: number;
  anchorX: number;
  /** The card's edges and centre in CSS pixels from the track's left edge. */
  left: number;
  right: number;
  centre: number;
  top: number;
  bottom: number;
  label: string;
  time: string;
  detail: string;
  /** What the lab says is under the playhead while scrubbing, or null. */
  scrubUs: number | null;
  view: TimelineView;
  busy: boolean;
  commits: number;
  lives: number;
}

/** Reads the card after the next animation frame, when anything the last input changed has been drawn. */
async function readCard(page: Page): Promise<CardRead> {
  return page.evaluate(
    () =>
      new Promise<CardRead>((resolve) =>
        requestAnimationFrame(() => {
          const layer = document.querySelector('.sw-card-layer') as HTMLElement;
          const c = layer.querySelector('.sw-card')!.getBoundingClientRect();
          const t = document.querySelector('.sw-gestures')!.getBoundingClientRect();
          const text = (p: string) => layer.querySelector(`[data-part="${p}"]`)!.textContent ?? '';
          const g = document.querySelector('[data-gestures]') as HTMLElement;
          const lab = (window as LabWindow).swTrackLab!;
          resolve({
            up: layer.dataset.cardUp === 'true',
            state: layer.dataset.cardState ?? '',
            interaction: layer.dataset.cardInteraction ?? '',
            timeUs: Number(layer.dataset.cardTimeUs),
            anchorX: Number(layer.dataset.cardAnchorX),
            left: c.left - t.left,
            right: c.right - t.left,
            centre: (c.left + c.right) / 2 - t.left,
            top: c.top - t.top,
            bottom: c.bottom - t.top,
            label: text('label'),
            time: text('time'),
            detail: text('detail'),
            scrubUs: g.dataset.scrubUs ? Number(g.dataset.scrubUs) : null,
            view: { ...lab.view },
            busy: lab.busy,
            commits: lab.commits,
            lives: lab.lives,
          });
        }),
      ),
  );
}

/** Logs, in the page, every time the card goes up or down, and the time of every pointer move on the track. */
async function watchCard(page: Page): Promise<void> {
  await page.evaluate(() => {
    const w = window as LabWindow;
    const log: Array<{ up: boolean; at: number }> = (w.swCardLog = []);
    const moves: number[] = (w.swMoves = []);
    const layer = document.querySelector('.sw-card-layer') as HTMLElement;
    new MutationObserver(() => {
      const up = layer.dataset.cardUp === 'true';
      if (log.length === 0 || log[log.length - 1].up !== up) log.push({ up, at: performance.now() });
    }).observe(layer, { attributes: true, attributeFilter: ['data-card-up'] });
    document.querySelector('.sw-gestures')!.addEventListener('pointermove', (e) => moves.push((e as PointerEvent).timeStamp));
  });
}

const cardLog = (page: Page) => page.evaluate(() => (window as LabWindow).swCardLog!.slice());

const histories = new Map<string, CoverageHistory>();
function historyOf(id: string): CoverageHistory {
  let h = histories.get(id);
  if (!h) {
    const c = labCase(id);
    h = prepareCoverageHistory({ ...c.coverage, nowUs: c.nowUs, loadedDays: c.loadedDays, timeZone: c.timeZone });
    histories.set(id, h);
  }
  return h;
}

/** The card the model gives for what was read, with the lab's fixed now. */
function expectedCard(id: string, read: CardRead, interaction: CardInteraction, keyPictureTimeUs: number | null = null) {
  return previewCardAt({ history: historyOf(id), timeUs: read.timeUs, nowUs: labCase(id).nowUs, view: read.view, interaction, keyPictureTimeUs });
}

/** The playhead's column, in CSS pixels, from a row of the canvas through the well below the knob. */
async function playheadColumn(page: Page, g: Geo): Promise<number> {
  const cols = await page.evaluate((y) => {
    const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
    const d = canvas.getContext('2d')!.getImageData(0, y, canvas.width, 1).data;
    const out: number[] = [];
    for (let i = 0; i < canvas.width; i++) if (d[i * 4] >= 235 && d[i * 4 + 1] >= 235 && d[i * 4 + 2] >= 235 && d[i * 4 + 3] >= 250) out.push(i);
    return out;
  }, Math.round(46 * g.dpr));
  expect(cols.length, 'white playhead columns in the well').toBeGreaterThan(0);
  return (cols.reduce((a, b) => a + b, 0) / cols.length + 0.5) / g.dpr;
}

/** The red channel of the canvas at CSS column `x` on the well's middle row, and 6 px to its right. */
async function hairlineAt(page: Page, g: Geo, x: number): Promise<{ at: number; beside: number }> {
  return page.evaluate(
    ([x, y, dpr]) =>
      new Promise<{ at: number; beside: number }>((resolve) =>
        requestAnimationFrame(() => {
          const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
          const ctx = canvas.getContext('2d')!;
          const px = (cx: number) => ctx.getImageData(Math.floor(cx * dpr), Math.round(y * dpr), 1, 1).data[0];
          resolve({ at: px(x), beside: px(x + 6) });
        }),
      ),
    [x, 38, g.dpr] as const,
  );
}

test.describe('the card while scrubbing', () => {
  for (const model of ['fixed', 'moving'] as const) {
    test(`${model} model: up past the slop, the time under the playhead, centred on its column, held in at both ends, gone after the commit`, async ({ page }) => {
      await openLab(page, { model });
      const g = await geo(page);
      await watchCard(page);
      const x0 = g.left + 0.5 * g.width;
      await page.mouse.move(x0, g.y);
      await page.mouse.down();
      await page.mouse.move(x0 + 3, g.y);
      expect((await readCard(page)).up, 'within the slop').toBe(false);
      await page.mouse.move(x0 + 8, g.y);
      const firstUp = await readCard(page);
      expect(firstUp.up, 'past the slop').toBe(true);
      expect(firstUp.interaction).toBe('drag');

      // Out to the left end, then to the right end, sampling the card at each step. Near either end the moving model
      // pans the view on its own every frame, and the card keeps up with it.
      const xs: number[] = [];
      for (let x = x0 + 8; x > g.left + 2; x -= 37) xs.push(x);
      xs.push(g.left + 2);
      for (let x = g.left + 2; x < g.left + g.width - 2; x += 41) xs.push(x);
      xs.push(g.left + g.width - 2);
      let clampedLeft = 0;
      let clampedRight = 0;
      for (const x of xs) {
        await page.mouse.move(x, g.y);
        const r = await readCard(page);
        expect(r.up).toBe(true);
        expect(r.timeUs, 'the card shows the time under the playhead').toBe(r.scrubUs);
        const want = expectedCard('normal', r, 'drag');
        expect([r.label, r.time, r.detail]).toEqual([want.label, want.timeText, want.detail]);
        const column = await playheadColumn(page, g);
        const half = 184 / 2;
        if (column < half) {
          clampedLeft += 1;
          expect(Math.abs(r.left), 'held in at the left end').toBeLessThanOrEqual(0.01);
        } else if (column > g.width - half) {
          clampedRight += 1;
          expect(Math.abs(r.right - g.width), 'held in at the right end').toBeLessThanOrEqual(0.01);
        } else {
          expect(Math.abs(r.centre - column), `centred on the playhead at ${x - g.left}`).toBeLessThanOrEqual(1);
        }
        expect(r.right - r.left).toBe(184);
        expect(Math.abs(r.bottom + 6), 'its bottom 6 px above the track').toBeLessThanOrEqual(0.01);
      }
      if (model === 'moving') {
        expect(clampedLeft).toBeGreaterThan(0);
        expect(clampedRight).toBeGreaterThan(0);
      } else {
        // The fixed model's playhead stands three quarters along, so the card is centred there throughout.
        expect([clampedLeft, clampedRight]).toEqual([0, 0]);
      }
      await page.mouse.up();
      await expect.poll(async () => (await readCard(page)).up, { timeout: 4_000 }).toBe(false);
      const end = await readCard(page);
      expect(end.commits + end.lives).toBe(1);
    });
  }

  test('goes down in the same task as the tab is hidden or the window loses focus, even right after an update, with no frame awaited', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    // A drag, dispatched in the page so that two updates and the hiding happen in one task.
    const drag = await page.evaluate(
      async ({ x, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const layer = document.querySelector('.sw-card-layer') as HTMLElement;
        const send = (type: string, cx: number, buttons: number) =>
          el.dispatchEvent(
            new PointerEvent(type, { bubbles: true, pointerId: 31, pointerType: 'mouse', isPrimary: true, clientX: cx, clientY: y, button: type === 'pointermove' ? -1 : 0, buttons }),
          );
        send('pointerdown', x, 1);
        send('pointermove', x + 20, 1);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const before = layer.dataset.cardUp;
        let frames = 0;
        requestAnimationFrame(() => (frames += 1));
        // In one task: an update applied at once in this frame, one kept for the next frame, then the tab hidden. Each
        // is let through to the card by a few microtasks (the component's flush), never by a frame.
        const settle = async () => {
          for (let i = 0; i < 20; i++) await Promise.resolve();
        };
        send('pointermove', x + 40, 1);
        await settle();
        const applied = layer.dataset.cardTimeUs;
        send('pointermove', x + 60, 1);
        await settle();
        const kept = layer.dataset.cardTimeUs === applied;
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
        document.dispatchEvent(new Event('visibilitychange'));
        // Still the same task: only microtasks run here, never an animation frame.
        await settle();
        const after = layer.dataset.cardUp;
        const seenFrames = frames;
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
        document.dispatchEvent(new Event('visibilitychange'));
        return { before, kept, after, frames: seenFrames };
      },
      { x: g.left + 400, y: g.y },
    );
    expect(drag).toEqual({ before: 'true', kept: true, after: 'false', frames: 0 });

    // A hover card, then two hover updates and the window losing focus in one task.
    await page.mouse.move(g.left + 600, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    const hover = await page.evaluate(
      async ({ x, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const layer = document.querySelector('.sw-card-layer') as HTMLElement;
        await new Promise((r) => requestAnimationFrame(r));
        const before = layer.dataset.cardUp;
        let frames = 0;
        requestAnimationFrame(() => (frames += 1));
        const settle = async () => {
          for (let i = 0; i < 20; i++) await Promise.resolve();
        };
        for (const dx of [5, 10]) {
          el.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, pointerType: 'mouse', clientX: x + dx, clientY: y, button: -1, buttons: 0 }));
          await settle();
        }
        const kept = layer.dataset.cardAnchorX !== String(x + 10 - el.getBoundingClientRect().left);
        window.dispatchEvent(new Event('blur'));
        await settle();
        return { before, kept, after: layer.dataset.cardUp, frames };
      },
      { x: g.left + 600, y: g.y },
    );
    expect(hover).toEqual({ before: 'true', kept: true, after: 'false', frames: 0 });
  });

  // The fixed model in Chrome and the moving model in WebKit (each holds 7 s; the unit tests take both models).
  for (const model of ['fixed', 'moving'] as const) {
    test(`${model} model: a drag held still at now stays live as the clock runs, and letting go goes live`, async ({ page, browserName }) => {
      test.skip((model === 'fixed') !== (browserName === 'chromium'), 'the other browser holds this model');
      // The fast clock hands the track a new now 20 times a second, in real time; at 5 minutes the live snap distance
      // is 6 s, so 7 s held still would have left the playhead behind it.
      await openLab(page, { caseId: 'live', model, spanUs: 5 * 60e6, clock: 'fast' });
      const g = await geo(page);
      await page.mouse.move(g.left + 0.5 * g.width, g.y);
      await page.mouse.down();
      let x: number;
      // Fixed: dragging left asks for later than now, and is held there.
      if (model === 'fixed') x = g.left + 0.5 * g.width - 200;
      else {
        // Just right of now, away from the edge where the edge pan runs.
        const lab = await page.evaluate(() => {
          const l = (window as LabWindow).swTrackLab!;
          return { startUs: l.view.startUs, spanUs: l.view.spanUs, nowUs: l.nowUs };
        });
        x = g.left + ((lab.nowUs - lab.startUs) / lab.spanUs) * g.width + 12;
        expect(x).toBeLessThan(g.left + g.width - 40);
      }
      await page.mouse.move((g.left + 0.5 * g.width + x) / 2, g.y);
      await page.mouse.move(x, g.y);
      const at = await readCard(page);
      expect([at.state, at.label]).toEqual(['live', 'Live']);
      await page.waitForTimeout(7_000);
      // Now is read on both sides of the card: the clock runs on between the reads, however long they take.
      const nowBefore = await page.evaluate(() => (window as LabWindow).swTrackLab!.nowUs);
      const held = await readCard(page);
      const nowUs = await page.evaluate(() => (window as LabWindow).swTrackLab!.nowUs);
      expect([held.up, held.state, held.label, held.detail]).toEqual([true, 'live', 'Live', 'Let go to go live']);
      expect(nowUs - at.timeUs, 'the clock ran on').toBeGreaterThan(6_500_000);
      expect(held.view.playheadUs, 'the playhead is at now').toBeGreaterThanOrEqual(nowBefore - 100_000);
      expect(held.view.playheadUs, 'the playhead is at now').toBeLessThanOrEqual(nowUs);
      await page.mouse.up();
      await expect.poll(async () => (await readCard(page)).lives).toBe(1);
      expect((await readCard(page)).commits).toBe(0);
    });
  }

  test('is up during a glide and a wheel pan in the fixed model, and stays down for a wheel pan in the moving model', async ({ page }) => {
    await openLab(page);
    let g = await geo(page);
    await watchCard(page);
    // A flick: quick moves and a release with speed start a glide; the card stays up through it and goes after.
    await page.mouse.move(g.left + 700, g.y);
    await page.mouse.down();
    for (let i = 1; i <= 6; i++) await page.mouse.move(g.left + 700 - 40 * i, g.y);
    await page.mouse.up();
    const gliding = await readCard(page);
    expect(gliding.busy, 'a glide is under way').toBe(true);
    expect(gliding.up, 'the card is up during the glide').toBe(true);
    await expect.poll(async () => (await readCard(page)).busy, { timeout: 5_000 }).toBe(false);
    const ended = await readCard(page);
    expect(ended.up, 'the card goes when the glide ends').toBe(false);
    // A fast glide may run on to the live edge: one commit or one go-live.
    expect(ended.commits + ended.lives).toBe(1);

    // A horizontal wheel over the track pans it (back in time: the glide may have ended live, at now): the card is up
    // until the pan commits.
    await page.mouse.move(g.left + 500, g.y);
    await page.mouse.move(g.left + 500, g.top + g.height + 80);
    await page.mouse.move(g.left + 500, g.y);
    await page.mouse.wheel(-120, 0);
    await expect.poll(async () => (await readCard(page)).busy).toBe(true);
    const panning = await readCard(page);
    expect([panning.up, panning.interaction]).toEqual([true, 'drag']);
    await expect.poll(async () => (await readCard(page)).busy, { timeout: 5_000 }).toBe(false);
    expect((await readCard(page)).up).toBe(false);

    // The moving model: a wheel pans the track, not the playhead; nothing is scrubbed and the card stays down.
    await openLab(page, { model: 'moving' });
    g = await geo(page);
    await watchCard(page);
    await page.mouse.move(g.left + 500, g.top + g.height + 80);
    const before = (await readCard(page)).view;
    await page.mouse.move(g.left + 500, g.y);
    await page.mouse.wheel(-120, 0);
    await expect.poll(async () => (await readCard(page)).view.endUs).not.toBe(before.endUs);
    await page.waitForTimeout(300);
    const log = await cardLog(page);
    const hovering = await page.evaluate(() => (window as LabWindow).swTrackLab!.hovers.length > 0);
    // Only the hover card (the mouse rested on the track) may have come up, never a scrub's.
    expect((await readCard(page)).interaction === 'drag' && (await readCard(page)).up).toBe(false);
    expect(log.length === 0 || hovering).toBe(true);
    expect(await page.evaluate(() => (window as LabWindow).swTrackLab!.reports.filter((r) => r.kind === 'scrub').length), 'no scrub').toBe(0);
  });

  test('the moving model holds the card in at both ends of a narrow track too', async ({ page }) => {
    await openLab(page, { model: 'moving' }, {}, { width: 390, height: 844 });
    const g = await geo(page);
    for (const [x, edge] of [[g.left + 1, 'left'], [g.left + g.width - 1, 'right']] as const) {
      await page.mouse.move(g.left + g.width / 2, g.y);
      await page.mouse.down();
      await page.mouse.move(g.left + g.width / 2 + 10, g.y);
      await page.mouse.move(x, g.y);
      const r = await readCard(page);
      expect(r.up).toBe(true);
      if (edge === 'left') expect(Math.abs(r.left)).toBeLessThanOrEqual(0.01);
      else expect(Math.abs(r.right - g.width)).toBeLessThanOrEqual(0.01);
      await page.mouse.up();
      await expect.poll(async () => (await readCard(page)).up).toBe(false);
    }
  });

  test('goes after going live and after a gesture taken away; a tap shows no card', async ({ page }) => {
    await openLab(page, { spanUs: 24 * 3600e6 });
    let g = await geo(page);
    await watchCard(page);
    // A drag towards now (to the left in the fixed model) held against it goes live on release.
    await page.mouse.move(g.left + 0.6 * g.width, g.y);
    await page.mouse.down();
    for (let i = 1; i <= 12; i++) await page.mouse.move(g.left + 0.6 * g.width - 40 * i, g.y);
    expect((await readCard(page)).up).toBe(true);
    await page.waitForTimeout(150);
    await page.mouse.up();
    await expect.poll(async () => (await readCard(page)).lives).toBe(1);
    await expect.poll(async () => (await readCard(page)).up).toBe(false);

    // Taken away mid-drag: down, nothing committed.
    await openLab(page);
    g = await geo(page);
    await watchCard(page);
    await page.mouse.move(g.left + 0.5 * g.width, g.y);
    await page.mouse.down();
    await page.mouse.move(g.left + 0.5 * g.width + 60, g.y);
    expect((await readCard(page)).up).toBe(true);
    await page.evaluate(() => (window as LabWindow).swTrackLab!.cancel());
    const away = await readCard(page);
    expect(away.up).toBe(false);
    expect(away.commits + away.lives).toBe(0);
    await page.mouse.up();

    // A tap: a press and a release with no movement shows no card from the press on.
    await openLab(page);
    g = await geo(page);
    await watchCard(page);
    await page.mouse.move(g.left + 0.4 * g.width, g.y);
    const pressedAt = await page.evaluate(() => performance.now());
    await page.mouse.down();
    await page.waitForTimeout(200);
    await page.mouse.up();
    await page.waitForTimeout(200);
    const after = await readCard(page);
    expect(after.commits).toBe(1);
    expect(after.up).toBe(false);
    expect((await cardLog(page)).filter((e) => e.up && e.at > pressedAt)).toEqual([]);
  });

  test('each state reached by dragging shows the label the model gives for it', async ({ page }) => {
    const seen = new Set<string>();
    const drag = async (id: string, settings: Partial<LabSettings>, from: number, dx: number, steps: number) => {
      await openLab(page, { caseId: id, ...settings });
      const g = await geo(page);
      await page.mouse.move(g.left + from * g.width, g.y);
      await page.mouse.down();
      for (let i = 1; i <= steps; i++) {
        await page.mouse.move(g.left + from * g.width + (dx * i) / steps, g.y);
        const r = await readCard(page);
        expect(r.up).toBe(true);
        const want = expectedCard(id, r, 'drag');
        expect([r.state, r.label, r.time, r.detail], `${id} step ${i}`).toEqual([want.state, want.label, want.timeText, want.detail]);
        seen.add(r.state);
      }
      await page.mouse.up();
    };
    // A gap and recorded footage either side of it, then the live edge.
    await drag('normal', {}, 0.5, 500, 25);
    await drag('normal', { spanUs: 24 * 3600e6 }, 0.6, -500, 20);
    // Yesterday still loading.
    await drag('midnight', {}, 0.7, 500, 20);
    // Only the sub stream.
    await drag('sub-only', {}, 0.5, 30, 3);
    // A camera that has recorded nothing.
    await drag('nothing', {}, 0.6, 300, 6);
    expect([...seen].sort()).toEqual(['gap', 'live', 'loading', 'no-footage', 'recorded', 'sub-only']);
  });

  test('hovering reaches what a drag is held back from: before the oldest footage and the future', async ({ page }) => {
    for (const [id, at, state, label] of [
      ['before-oldest', 0.15, 'before-oldest', 'No recording'],
      ['live', 0.92, 'future', 'Later than now'],
    ] as const) {
      await openLab(page, { caseId: id });
      const g = await geo(page);
      await page.mouse.move(g.left + at * g.width, g.y);
      await expect.poll(async () => (await readCard(page)).up).toBe(true);
      const r = await readCard(page);
      expect([r.state, r.label, r.interaction]).toEqual([state, label, 'hover']);
      expect(r.detail).not.toMatch(/let go/i);
    }
  });
});

test.describe('the picture slot', () => {
  test('keeps the slot size for the snippet through footage, a gap and a day loading, and gives it the frame time or null', async ({ page }) => {
    const states = new Set<string>();
    for (const [id, from, dx, steps] of [
      ['normal', 0.5, 500, 25],
      ['midnight', 0.7, 500, 20],
    ] as const) {
      await openLab(page, { caseId: id });
      const g = await geo(page);
      // Before the card has ever been up the snippet is given no frame time, whatever is under the playhead.
      const atFirst = await page.evaluate(() => [...(window as LabWindow).swTrackLab!.pictures]);
      expect(atFirst.length, `${id}: the snippet was drawn at the start`).toBeGreaterThan(0);
      for (const p of atFirst) expect(p, `${id}: before the card has been up`).toMatchObject({ frameTimeUs: null, up: false, size: 'normal' });
      await page.mouse.move(g.left + from * g.width, g.y);
      await page.mouse.down();
      for (let i = 1; i <= steps; i++) {
        await page.mouse.move(g.left + from * g.width + (dx * i) / steps, g.y);
        const r = await readCard(page);
        states.add(r.state);
        const last = await page.evaluate(() => (window as LabWindow).swTrackLab!.pictures.at(-1)!);
        const want = expectedCard(id, r, 'drag');
        expect(last, `${id} step ${i} (${r.state})`).toMatchObject({ frameTimeUs: want.picture.kind === 'frame' ? want.picture.frameTimeUs : null, up: true, size: 'normal' });
      }
      await page.mouse.up();
      await expect.poll(async () => (await readCard(page)).up).toBe(false);
      const after = await page.evaluate(() => {
        const lab = (window as LabWindow).swTrackLab!;
        return { last: lab.pictures.at(-1)!, sizes: [...new Set(lab.pictureSizes)], zero: lab.pictures.some((p) => p.frameTimeUs === 0) };
      });
      expect(after.last.up, 'told the card is down').toBe(false);
      expect(after.zero).toBe(false);
      expect(after.sizes, `${id}: every size the snippet's element had`).toEqual(['172×97']);
    }
    for (const s of ['recorded', 'gap', 'loading']) expect([...states], s).toContain(s);
  });

  test('shows the card\'s placeholder in the frame slot, at the slot\'s size, when there is no picture snippet', async ({ page }) => {
    await openLab(page, {}, { noPicture: true });
    const g = await geo(page);
    await page.mouse.move(g.left + 290, g.y);
    await page.mouse.move(g.left + 300, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    expect((await readCard(page)).state).toBe('recorded');
    const slot = await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      const frame = layer.querySelector('[data-part="picture"] > .frame')!;
      const ph = frame.querySelector('.placeholder');
      const box = (el: Element) => {
        const r = el.getBoundingClientRect();
        return `${r.width}×${r.height}`;
      };
      const pr = ph?.getBoundingClientRect();
      const fr = frame.getBoundingClientRect();
      return {
        frame: box(frame),
        placeholder: !!ph,
        visible: !!ph && getComputedStyle(ph).visibility === 'visible' && getComputedStyle(ph).display !== 'none',
        inside: !!pr && pr.left >= fr.left && pr.right <= fr.right && pr.top >= fr.top && pr.bottom <= fr.bottom && pr.width > 0,
        labPictures: layer.querySelectorAll('.lab-picture').length,
      };
    });
    expect(slot).toEqual({ frame: '172×97', placeholder: true, visible: true, inside: true, labPictures: 0 });
  });

  test('says "picture from" the key picture the parent gives when it is a different second', async ({ page }) => {
    await openLab(page, {}, { keyBeforeS: 7 });
    const g = await geo(page);
    await page.mouse.move(g.left + 290, g.y);
    await page.mouse.move(g.left + 300, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    const r = await readCard(page);
    expect(r.state).toBe('recorded');
    const keyUs = r.timeUs - 7_000_000;
    const want = expectedCard('normal', r, 'hover', keyUs);
    expect(want.detail).toMatch(/^picture from \d\d:\d\d:\d\d$/);
    expect([r.label, r.time, r.detail]).toEqual([want.label, want.timeText, want.detail]);
    const last = await page.evaluate(() => (window as LabWindow).swTrackLab!.pictures.at(-1)!);
    expect(last.frameTimeUs).toBe(keyUs);
  });
});

test.describe('the card while hovering', () => {
  test('waits for the mouse to rest, follows it, and goes on leave and when a press begins; the hairline follows it too', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    await watchCard(page);
    const x = 400;
    await page.mouse.move(g.left + x - 20, g.y);
    await page.mouse.move(g.left + x, g.y);
    // Timed in the page, from the last pointer move to the card going up: the test's own round trips do not count.
    await expect.poll(async () => (await readCard(page)).up, { timeout: 1_000 }).toBe(true);
    const timing = await page.evaluate(() => {
      const w = window as LabWindow;
      const lastMove = w.swMoves![w.swMoves!.length - 1];
      const up = w.swCardLog!.find((e) => e.up)!.at;
      return { rest: up - lastMove };
    });
    expect(timing.rest, 'nothing for 100 ms after the pointer comes to rest').toBeGreaterThanOrEqual(100);
    // Real timers on a shared machine: the upper bound only says the rest ran out and the card came.
    expect(timing.rest, 'the card by 500 ms').toBeLessThanOrEqual(500);
    let r = await readCard(page);
    expect(r.interaction).toBe('hover');
    expect(Math.abs(r.centre - x)).toBeLessThanOrEqual(0.01);
    const want = expectedCard('normal', r, 'hover');
    expect([r.label, r.time, r.detail]).toEqual([want.label, want.timeText, want.detail]);

    // The hairline at the pointer's column, brighter than the well beside it.
    let line = await hairlineAt(page, g, x);
    expect(line.at - line.beside, `hairline ${JSON.stringify(line)}`).toBeGreaterThan(40);

    // It follows without waiting.
    for (const nx of [460, 520, 700, 30]) {
      await page.mouse.move(g.left + nx, g.y);
      r = await readCard(page);
      expect(r.up).toBe(true);
      if (nx >= 92) expect(Math.abs(r.centre - nx)).toBeLessThanOrEqual(0.01);
      else expect(Math.abs(r.left)).toBeLessThanOrEqual(0.01);
      expect(Math.abs(r.anchorX - nx)).toBeLessThanOrEqual(0.5);
      line = await hairlineAt(page, g, nx);
      expect(line.at - line.beside).toBeGreaterThan(40);
    }
    expect((await hairlineAt(page, g, x)).at - (await hairlineAt(page, g, x)).beside, 'the old hairline is erased').toBeLessThan(5);

    // Leaving the track: the card goes and the hairline is erased.
    await page.mouse.move(g.left + 30, g.top + g.height + 60);
    r = await readCard(page);
    expect(r.up).toBe(false);
    line = await hairlineAt(page, g, 30);
    expect(Math.abs(line.at - line.beside)).toBeLessThan(5);
    const hovers = await page.evaluate(() => (window as LabWindow).swTrackLab!.hovers.map((h) => h.hover));
    expect(hovers.at(-1)).toBeNull();

    // A press ends it.
    await page.mouse.move(g.left + 300, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    await page.mouse.down();
    r = await readCard(page);
    expect(r.up).toBe(false);
    expect((await hairlineAt(page, g, 300)).at - (await hairlineAt(page, g, 300)).beside).toBeLessThan(5);
    await page.mouse.up();
  });

  test('a right or middle press ends the hover, starts no drag and leaves the browser its menu', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    await watchCard(page);
    await page.evaluate(() => {
      const w = window as Window & { swMenus?: boolean[] };
      w.swMenus = [];
      // On the document, after the track's own listener: whether the track kept the menu from opening.
      document.addEventListener('contextmenu', (e) => w.swMenus!.push(e.defaultPrevented));
    });
    for (const button of ['right', 'middle'] as const) {
      const x = button === 'right' ? 400 : 600;
      await page.mouse.move(g.left + x - 10, g.y);
      await page.mouse.move(g.left + x, g.y);
      await expect.poll(async () => (await readCard(page)).up).toBe(true);
      expect((await hairlineAt(page, g, x)).at - (await hairlineAt(page, g, x)).beside).toBeGreaterThan(40);
      await page.mouse.down({ button });
      const r = await readCard(page);
      expect(r.up, `${button} press takes the card down`).toBe(false);
      expect(r.busy, 'no gesture').toBe(false);
      const line = await hairlineAt(page, g, x);
      expect(Math.abs(line.at - line.beside), 'the hairline is erased').toBeLessThan(5);
      const captured = await page.evaluate(() => {
        const el = document.querySelector('.sw-gestures')!;
        return [1, 2, 3].some((id) => {
          try {
            return el.hasPointerCapture(id);
          } catch {
            return false;
          }
        });
      });
      expect(captured, 'the pointer is not captured').toBe(false);
      await page.mouse.up({ button });
    }
    expect(await page.evaluate(() => (window as Window & { swMenus?: boolean[] }).swMenus), 'the menu opens at rest').toEqual([false]);
    expect(await page.evaluate(() => (window as LabWindow).swTrackLab!.reports.length), 'nothing reported').toBe(0);

    // A right press 40 ms into the rest: the rest is cancelled, and the card is still down 400 ms later. Should the
    // test itself be slow enough for the card to come up before the press, the attempt is made again.
    let attempts = 0;
    for (;;) {
      attempts += 1;
      await page.mouse.move(g.left + 200, g.top + g.height + 80);
      await expect.poll(async () => (await readCard(page)).up).toBe(false);
      const since = (await cardLog(page)).length;
      await page.mouse.move(g.left + 250, g.y);
      await page.waitForTimeout(40);
      await page.mouse.down({ button: 'right' });
      const early = (await cardLog(page)).slice(since).some((e) => e.up);
      if (early && attempts < 4) {
        await page.mouse.up({ button: 'right' });
        continue;
      }
      expect(early, 'the press came before the rest ran out').toBe(false);
      await page.waitForTimeout(400);
      expect((await cardLog(page)).slice(since).filter((e) => e.up)).toEqual([]);
      expect((await readCard(page)).up).toBe(false);
      await page.mouse.up({ button: 'right' });
      break;
    }
  });

  test('the card and the hairline always agree: a narrowed track ends the hover, and the edges give both or neither', async ({ page }) => {
    await openLab(page);
    let g = await geo(page);
    expect(g.width).toBeGreaterThan(760);
    await page.mouse.move(g.left + 690, g.y);
    await page.mouse.move(g.left + 700, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    expect((await hairlineAt(page, g, 700)).at - (await hairlineAt(page, g, 700)).beside).toBeGreaterThan(40);
    // Narrow the window so the track is under 700 px, without moving the mouse.
    await page.setViewportSize({ width: 700, height: 900 });
    await expect.poll(async () => (await geo(page)).width).toBeLessThan(700);
    g = await geo(page);
    // The track hears of its new width from a resize observer, after the frame's own callbacks.
    await expect.poll(async () => (await readCard(page)).up, { timeout: 1_000, message: 'the card is down' }).toBe(false);
    const hovers = await page.evaluate(() => (window as LabWindow).swTrackLab!.hovers.map((h) => h.hover));
    expect(hovers.at(-1), 'the hover ended').toBeNull();
    // No hairline at the right edge, where a hover held to the track would draw one: the edge is the same as once the
    // mouse has gone from the track.
    const rightEdge = () =>
      page.evaluate(
        ([y, dpr]) =>
          new Promise<number[]>((resolve) =>
            requestAnimationFrame(() => {
              const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
              const d = canvas.getContext('2d')!.getImageData(canvas.width - Math.round(8 * dpr), Math.round(y * dpr), Math.round(8 * dpr), 1).data;
              const reds: number[] = [];
              for (let i = 0; i < d.length; i += 4) reds.push(d[i]);
              resolve(reds);
            }),
          ),
        [38, g.dpr] as const,
      );
    const resting = await rightEdge();
    await page.mouse.move(10, g.top + g.height + 80);
    await page.waitForTimeout(100);
    expect(resting, 'no hairline at the right edge').toEqual(await rightEdge());

    // Fractional places at both edges: either both card and hairline, or neither.
    await page.setViewportSize({ width: 1440, height: 900 });
    await expect.poll(async () => (await geo(page)).width).toBeGreaterThan(760);
    g = await geo(page);
    const columnRed = (cssX: number) =>
      page.evaluate(
        ([x, y, dpr]) =>
          new Promise<number>((resolve) =>
            requestAnimationFrame(() => {
              const canvas = document.querySelector('.sw-track canvas') as HTMLCanvasElement;
              const col = Math.max(0, Math.min(canvas.width - 1, Math.floor(x * dpr)));
              resolve(canvas.getContext('2d')!.getImageData(col, Math.round(y * dpr), 1, 1).data[0]);
            }),
          ),
        [cssX, 38, g.dpr] as const,
      );
    const seen: string[] = [];
    for (const [dx, column] of [
      [0.3, 0],
      [-0.3, 0],
      [g.width - 0.3, g.width - 0.01],
      [g.width + 0.3, g.width - 0.01],
    ] as const) {
      await page.mouse.move(g.left + 300, g.y);
      await page.mouse.move(g.left + dx, g.y);
      await page.waitForTimeout(300);
      const up = (await readCard(page)).up;
      const withHover = await columnRed(column);
      await page.mouse.move(g.left + 300, g.top + g.height + 80);
      await expect.poll(async () => (await readCard(page)).up).toBe(false);
      const without = await columnRed(column);
      const line = withHover - without > 20;
      expect(line, `at ${dx}: card ${up}, hairline ${withHover} over ${without}`).toBe(up);
      seen.push(`${dx}:${up}`);
    }
    // Inside the track, a fraction from either edge, both are there.
    expect(seen[0].endsWith('true') && seen[2].endsWith('true'), seen.join(' ')).toBe(true);
  });

  test('is ended by the window losing focus, the tab being hidden and the track being removed', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    for (const how of ['blur', 'hidden', 'removed'] as const) {
      const x = how === 'blur' ? 300 : how === 'hidden' ? 500 : 700;
      await page.mouse.move(g.left + x - 10, g.y);
      await page.mouse.move(g.left + x, g.y);
      await expect.poll(async () => (await readCard(page)).up).toBe(true);
      expect((await hairlineAt(page, g, x)).at - (await hairlineAt(page, g, x)).beside).toBeGreaterThan(40);
      await page.evaluate((how) => {
        if (how === 'blur') window.dispatchEvent(new Event('blur'));
        else if (how === 'hidden') {
          Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
          document.dispatchEvent(new Event('visibilitychange'));
          Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
          document.dispatchEvent(new Event('visibilitychange'));
        } else (window as LabWindow).swTrackLab!.setMounted(false);
      }, how);
      const hovers = await page.evaluate(() => (window as LabWindow).swTrackLab!.hovers.map((h) => h.hover));
      expect(hovers.at(-1), `${how}: the hover ended`).toBeNull();
      if (how === 'removed') {
        await expect(page.locator('.sw-card-layer')).toHaveCount(0);
        break;
      }
      expect((await readCard(page)).up, `${how}: the card is down`).toBe(false);
      const line = await hairlineAt(page, g, x);
      expect(Math.abs(line.at - line.beside), `${how}: the hairline is erased`).toBeLessThan(5);
      // Off the track and back, for the next one.
      await page.mouse.move(g.left + x, g.top + g.height + 80);
    }
  });

  test('the card coming up after the rest draws the track not at all', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    await page.mouse.move(g.left + 300, g.top + g.height + 80);
    // In the page: a hover move, two frames for its hairline, then the rest running out and the card coming up.
    const r = await page.evaluate(
      async ({ x, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const layer = document.querySelector('.sw-card-layer') as HTMLElement;
        const lab = (window as LabWindow).swTrackLab!;
        const frame = () => new Promise((res) => requestAnimationFrame(res));
        const began = performance.now();
        el.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, pointerType: 'mouse', clientX: x, clientY: y, button: -1, buttons: 0 }));
        await frame();
        await frame();
        // The card is still down two frames in, unless the frames were so late that the rest (120 ms) had run out.
        const early = performance.now() - began < 100 ? layer.dataset.cardUp : 'false';
        const draws = lab.draws;
        for (let i = 0; i < 60 && layer.dataset.cardUp !== 'true'; i++) await frame();
        await frame();
        await frame();
        return { early, up: layer.dataset.cardUp, draws: lab.draws - draws };
      },
      { x: g.left + 300, y: g.y },
    );
    expect(r).toEqual({ early: 'false', up: 'true', draws: 0 });
  });

  test('a finger or a pen causes no hover report, hairline or card', async ({ page, browserName }) => {
    await openLab(page);
    const g = await geo(page);
    await watchCard(page);
    const x = g.left + 400;
    if (browserName === 'chromium') {
      const cdp: CDPSession = await page.context().newCDPSession(page);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ id: 1, x, y: g.y }] });
      await page.waitForTimeout(200);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    }
    // A finger and a pen that move over the track without touching it (dispatched in both browsers).
    for (const pointerType of ['touch', 'pen']) {
      await page.evaluate(
        ({ x, y, pointerType }) => {
          const el = document.querySelector('.sw-gestures')!;
          for (let i = 0; i < 5; i++)
            el.dispatchEvent(
              new PointerEvent('pointermove', { bubbles: true, pointerId: 40, pointerType, clientX: x + i * 6, clientY: y, button: -1, buttons: 0 }),
            );
        },
        { x, y: g.y, pointerType },
      );
    }
    await page.waitForTimeout(250);
    const hovers = await page.evaluate(() => (window as LabWindow).swTrackLab!.hovers.length);
    expect(hovers).toBe(0);
    expect((await cardLog(page)).filter((e) => e.up)).toEqual([]);
    const line = await hairlineAt(page, g, 400);
    expect(Math.abs(line.at - line.beside)).toBeLessThan(5);
  });

  test('draws the track no more often than the pointer moves during a hover sweep', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    await page.mouse.move(g.left + 100, g.y);
    await page.waitForTimeout(200);
    const before = await page.evaluate(() => (window as LabWindow).swTrackLab!.draws);
    let moves = 0;
    for (let x = 100; x < g.width - 100; x += 12) {
      await page.mouse.move(g.left + x, g.y);
      moves += 1;
    }
    await page.waitForTimeout(200);
    const draws = (await page.evaluate(() => (window as LabWindow).swTrackLab!.draws)) - before;
    expect(draws).toBeGreaterThan(0);
    expect(draws).toBeLessThanOrEqual(moves);
  });
});

test.describe('the lab', () => {
  for (const viewport of [
    { width: 1440, height: 900 },
    { width: 1280, height: 800 },
  ]) {
    test(`shows the whole card at ${viewport.width} × ${viewport.height}, scrolled to the top, for a hover and a drag`, async ({ page }) => {
      await openLab(page, {}, {}, viewport);
      expect(await page.evaluate(() => scrollY)).toBe(0);
      const g = await geo(page);
      const top = () =>
        page.evaluate(() => new Promise<number>((r) => requestAnimationFrame(() => r(document.querySelector('.sw-card-layer')!.getBoundingClientRect().top))));
      await page.mouse.move(g.left + 290, g.y);
      await page.mouse.move(g.left + 300, g.y);
      await expect.poll(async () => (await readCard(page)).up).toBe(true);
      const hover = await top();
      await page.mouse.down();
      await page.mouse.move(g.left + 340, g.y);
      expect((await readCard(page)).interaction).toBe('drag');
      const drag = await top();
      await page.mouse.up();
      expect({ hover, drag }, 'the card\'s top edge is inside the window').toEqual({ hover: expect.any(Number), drag: expect.any(Number) });
      expect(hover, `hover top ${hover}`).toBeGreaterThanOrEqual(0);
      expect(drag, `drag top ${drag}`).toBeGreaterThanOrEqual(0);
    });
  }
});

test.describe('a hover costs a repaint', () => {
  test('50 hover moves across the busy day build no scene after the first; one repaint and one full draw timed', async ({ page, browserName }) => {
    await openLab(page, { caseId: 'busy' });
    const g = await geo(page);
    await page.mouse.move(g.left + 100, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    const counts = () =>
      page.evaluate(() => {
        const l = (window as LabWindow).swTrackLab!;
        return { scenes: l.scenes, repaints: l.repaintMs.length };
      });
    const before = await counts();
    for (let i = 1; i <= 50; i++) await page.mouse.move(g.left + 100 + 18 * i, g.y);
    await page.waitForTimeout(100);
    const after = await counts();
    expect(after.scenes - before.scenes, 'scene builds during the hover').toBe(0);
    // How many frames the 50 moves span depends on how fast they were sent; the moves below, sent in step with the
    // frames, are the ones counted.
    expect(after.repaints - before.repaints, 'repaints').toBeGreaterThan(0);

    // The timing figures. WebKit's clock counts whole milliseconds here, so each figure is a mean over many
    // draws: 160 hover moves sent in the page, one a frame, for the repaints, and 100 full draws (scene and paint), one
    // a frame.
    const figures = await page.evaluate(
      async ({ x0, y }) => {
        const el = document.querySelector('.sw-gestures')!;
        const l = (window as LabWindow).swTrackLab!;
        const from = l.repaintMs.length;
        const scenes = l.scenes;
        for (let i = 0; i < 160; i++) {
          el.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, pointerType: 'mouse', clientX: x0 + 3 * (i % 300), clientY: y, button: -1, buttons: 0 }));
          await new Promise((r) => requestAnimationFrame(r));
        }
        const repaints = l.repaintMs.slice(from);
        // Full draws one a frame too, as a draw in the track's own frame would be.
        let full = 0;
        for (let i = 0; i < 100; i++) {
          await new Promise((r) => requestAnimationFrame(r));
          full += l.redraw(1)[0];
        }
        const fullMs = full / 100;
        return { repaints: repaints.length, repaintMs: repaints.reduce((a, b) => a + b, 0) / Math.max(1, repaints.length), fullMs, scenes: l.scenes - scenes - 100 };
      },
      { x0: g.left + 100, y: g.y },
    );
    expect(figures.scenes, 'no scene built by the 160 hover moves').toBe(0);
    expect(figures.repaints, 'repaints for the 160 hover moves').toBeGreaterThanOrEqual(40);
    console.log(
      `${browserName} busy day at 24 h: hover repaint mean ${figures.repaintMs.toFixed(3)} ms over ${figures.repaints}, full draw mean ${figures.fullMs.toFixed(3)} ms over 100`,
    );
  });
});

test.describe('the card is cheap and inert', () => {
  test('keeps the same elements through a long drag, creating and removing none', async ({ page }) => {
    await openLab(page, { model: 'moving' });
    const g = await geo(page);
    await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      const w = window as Window & { swTagged?: Element[]; swAdded?: number };
      w.swTagged = [layer, ...layer.querySelectorAll('*')];
      w.swTagged.forEach((el, i) => ((el as Element & { swTag?: number }).swTag = i));
      w.swAdded = 0;
      new MutationObserver((list) => {
        for (const m of list) for (const n of [...m.addedNodes, ...m.removedNodes]) if (n.nodeType === Node.ELEMENT_NODE) w.swAdded! += 1;
      }).observe(layer, { childList: true, subtree: true });
    });
    await page.mouse.move(g.left + 0.5 * g.width, g.y);
    await page.mouse.down();
    let states = new Set<string>();
    for (let i = 1; i <= 120; i++) {
      await page.mouse.move(g.left + 0.5 * g.width + 6 * Math.round(60 * Math.sin(i / 9)), g.y);
      if (i % 10 === 0) states.add((await readCard(page)).label);
    }
    await page.mouse.up();
    const same = await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      const w = window as Window & { swTagged?: Element[]; swAdded?: number };
      const now = [layer, ...layer.querySelectorAll('*')];
      return {
        count: [now.length, w.swTagged!.length],
        same: now.every((el, i) => el === w.swTagged![i] && (el as Element & { swTag?: number }).swTag === i),
        added: w.swAdded,
      };
    });
    expect(states.size, 'the drag passed through more than one state').toBeGreaterThan(1);
    expect(same).toEqual({ count: [same.count[1], same.count[1]], same: true, added: 0 });
    states = new Set();
  });

  test('takes no pointer events: a press where the card is drawn over the track starts a drag', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    await page.mouse.move(g.left + 500, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    // What is under the card's middle is not the card.
    const hit = await page.evaluate(() => {
      const c = document.querySelector('.sw-card')!.getBoundingClientRect();
      const el = document.elementFromPoint((c.left + c.right) / 2, (c.top + c.bottom) / 2);
      return { inCard: !!el?.closest('.sw-card-layer'), events: getComputedStyle(document.querySelector('.sw-card-layer')!).pointerEvents };
    });
    expect(hit).toEqual({ inCard: false, events: 'none' });
    // The card is drawn above the track; moved down over it for this test, a press inside its box over the track
    // still reaches the track.
    await page.evaluate(() => {
      const layer = document.querySelector('.sw-card-layer')!;
      (window as Window & { swLower?: Animation }).swLower = layer.animate([{ bottom: '0px' }, { bottom: '0px' }], { duration: 0, fill: 'forwards' });
    });
    const over = await readCard(page);
    expect(over.bottom).toBeGreaterThan(g.height - 1);
    const at = { x: g.left + over.centre, y: g.top + g.height / 2 };
    const under = await page.evaluate(({ x, y }) => !!document.elementFromPoint(x, y)?.closest('.sw-gestures'), at);
    expect(under).toBe(true);
    await page.mouse.move(at.x, at.y);
    await page.mouse.down();
    await page.mouse.move(at.x + 40, at.y);
    const dragging = await readCard(page);
    expect(dragging.busy).toBe(true);
    expect(dragging.up).toBe(true);
    expect(dragging.interaction).toBe('drag');
    await page.mouse.up();
    await expect.poll(async () => (await readCard(page)).commits).toBe(1);
    await page.evaluate(() => (window as Window & { swLower?: Animation }).swLower!.cancel());
  });

  test('leaves no animation running once the card has gone down from a day loading', async ({ page }) => {
    await openLab(page, { caseId: 'midnight' });
    const g = await geo(page);
    const running = () =>
      page.evaluate(() => {
        const layer = document.querySelector('.sw-card-layer')!;
        return document
          .getAnimations()
          .filter((a) => a.playState === 'running')
          .filter((a) => {
            const target = (a.effect as KeyframeEffect | null)?.target;
            return !!target && layer.contains(target);
          })
          .map((a) => ((a.effect as KeyframeEffect).target as Element).className);
      });
    for (const how of ['hover', 'drag'] as const) {
      await page.mouse.move(g.left + 10, g.y);
      if (how === 'hover') await page.waitForTimeout(200);
      else await page.mouse.down();
      let found = false;
      for (let x = 10; x < g.width && !found; x += 12) {
        await page.mouse.move(g.left + (how === 'hover' ? x : 10 + (x - 10) / 2), g.y);
        const r = await readCard(page);
        found = r.up && r.state === 'loading';
      }
      expect(found, `${how} reached the day loading`).toBe(true);
      expect((await running()).some((c) => c.includes('spinner')), 'the spinner turns while the card is up').toBe(true);
      if (how === 'hover') await page.mouse.move(g.left + 10, g.top + g.height + 80);
      else await page.mouse.up();
      await expect.poll(async () => (await readCard(page)).up).toBe(false);
      // Past the fade.
      await page.waitForTimeout(300);
      expect(await running(), `${how}: nothing running in the card once it is down`).toEqual([]);
      expect(await page.evaluate(() => document.querySelector('.sw-card-layer')!.getAttribute('data-card-state'))).toBe('loading');
    }
  });

  test('has no entry in the accessibility tree', async ({ page }) => {
    await openLab(page);
    const g = await geo(page);
    await page.mouse.move(g.left + 300, g.y);
    await expect.poll(async () => (await readCard(page)).up).toBe(true);
    const r = await readCard(page);
    const tree = await page.locator('main').ariaSnapshot();
    expect(tree).not.toContain(r.time);
    expect(tree).not.toContain(r.label);
    expect(await page.locator('.sw-card-layer').getAttribute('aria-hidden')).toBe('true');
    await expect(page.getByRole('img', { name: r.time })).toHaveCount(0);
  });

  for (const motion of ['reduce', 'no-preference'] as const) {
    test(`fades in and out ${motion === 'reduce' ? 'not at all under reduced motion' : 'as the prototype does'}`, async ({ page }) => {
      await page.emulateMedia({ reducedMotion: motion });
      await openLab(page);
      const g = await geo(page);
      // Transitions on the layer, as they start, in the page: no race between a 140 ms fade and the test's round trips.
      await page.evaluate(() => {
        const w = window as Window & { swFades?: string[] };
        w.swFades = [];
        document.querySelector('.sw-card-layer')!.addEventListener('transitionstart', (e) => w.swFades!.push((e as TransitionEvent).propertyName));
      });
      const style = await page.evaluate(() => {
        const s = getComputedStyle(document.querySelector('.sw-card-layer')!);
        return { property: s.transitionProperty, duration: s.transitionDuration };
      });
      await page.mouse.move(g.left + 300, g.y);
      await page.mouse.down();
      await page.mouse.move(g.left + 340, g.y);
      await expect.poll(async () => (await readCard(page)).up).toBe(true);
      await expect.poll(() => page.evaluate(() => Number(getComputedStyle(document.querySelector('.sw-card-layer')!).opacity))).toBe(1);
      await page.mouse.up();
      await expect.poll(async () => (await readCard(page)).up).toBe(false);
      await expect.poll(() => page.evaluate(() => Number(getComputedStyle(document.querySelector('.sw-card-layer')!).opacity))).toBe(0);
      const fades = await page.evaluate(() => (window as Window & { swFades?: string[] }).swFades!);
      if (motion === 'reduce') {
        expect(style.duration).toBe('0s');
        expect(fades, 'no transition starts').toEqual([]);
      } else {
        expect(style).toEqual({ property: 'opacity', duration: '0.14s' });
        expect(fades, 'a transition on opacity started going up and again going down').toEqual(['opacity', 'opacity']);
      }
    });
  }
});

// ---------------------------------------------------------------------------------------------------------------
// The measured check: for each layout size, each playhead model,
// each span and three lab cases that between them have a gap, a day loading, the oldest footage, the live edge and the
// future in reach, the pointer sweeps the whole track, hovering (where the layout has a mouse), then dragging out and
// back with the button held. Each step is one pointer event sent in the page, then the frame that shows it, then the
// measurement of the card's box and the boxes of the picture, row 1, its label and time, row 2, its icon slot and
// detail, then the next step: every measurement belongs to its own step, which the page checks (a hover step's card
// stands over that step's x, a drag step's card says the time the drag reported for it). Every layout must give one
// card size and one inner layout, the design table's.
//
// Step sizes: the boxes are fixed by tokens whatever the card shows, so what a sweep has to reach is every state the
// card can show and both clamped ends, at enough places to catch content that moves a box. About 35 places a pass
// does that: 40 px on the 1440 px desktop track, 10 px on the phone's portrait track and 24 px on its landscape one. The
// way back runs half a step off the way out, and the hover a quarter of a step, so the three passes stand at different
// places. Chrome runs every layout, model, span and case; WebKit runs every layout and model at one span and two cases.
// Cases change by the address fragment, without a page load: the lab puts the case's own view back for each.

const SWEEP_LAYOUTS = [
  { name: 'desktop', viewport: { width: 1440, height: 900 }, size: 'normal', pointer: 'mouse', hover: true, stepPx: 40 },
  { name: 'phone portrait', viewport: { width: 390, height: 844 }, size: 'normal', pointer: 'touch', hover: false, stepPx: 10 },
  { name: 'phone landscape', viewport: { width: 844, height: 390 }, size: 'compact', pointer: 'touch', hover: false, stepPx: 24 },
] as const;
const SWEEP_MODELS = ['fixed', 'moving'] as const;
const SWEEP_SPANS: Array<[string, number]> = [
  ['5 min', 5 * 60e6],
  ['1 h', 3600e6],
  ['24 h', 24 * 3600e6],
];
/** A normal day with gaps and the future; across midnight with yesterday loading and the live edge; the oldest footage. */
const SWEEP_CASES = ['normal', 'midnight', 'before-oldest'] as const;
/** WebKit's thinner set: one span and two cases (a gap, the future, a day loading, the live edge), every layout and model. */
const WEBKIT_SPANS: Array<[string, number]> = [['1 h', 3600e6]];
const WEBKIT_CASES = ['normal', 'midnight'] as const;

interface SweepTally {
  steps: number;
  measurements: number;
  /** Steps after which the card was not up, by pass and step number. */
  notUp: string[];
  /** Steps whose measured card did not belong to the step (another x, or another time than the drag reported). */
  strays: string[];
  sizes: Record<string, number>;
  inners: Record<string, number>;
  states: Record<string, number>;
  trimmed: number;
  downAfter: boolean;
}

/** One sweep, run in the page: a step, its frame, the measurement, the next step. */
async function sweep(page: Page, o: { hover: boolean; pointerType: 'mouse' | 'touch'; stepPx: number }): Promise<SweepTally> {
  return page.evaluate(
    async ({ hover, pointerType, stepPx, parts }) => {
      const el = document.querySelector('.sw-gestures') as HTMLElement;
      const layer = document.querySelector('.sw-card-layer') as HTMLElement;
      const card = layer.querySelector('.sw-card') as HTMLElement;
      const gestures = document.querySelector('[data-gestures]') as HTMLElement;
      const rect = el.getBoundingClientRect();
      const y = rect.top + rect.height * 0.42;
      const w = rect.width;
      const places = (offset: number) => {
        const out: number[] = [];
        for (let x = 3 + offset; x <= w - 3; x += stepPx) out.push(x);
        return out;
      };
      const frame = () => new Promise((r) => requestAnimationFrame(r));
      const round = (v: number) => Math.round(v * 100) / 100;
      const bump = (m: Record<string, number>, k: string) => (m[k] = (m[k] ?? 0) + 1);
      const t: SweepTally = { steps: 0, measurements: 0, notUp: [], strays: [], sizes: {}, inners: {}, states: {}, trimmed: 0, downAfter: false };
      const send = (type: string, x: number, buttons: number) =>
        el.dispatchEvent(
          new PointerEvent(type, { bubbles: true, pointerId: 41, pointerType, isPrimary: true, clientX: rect.left + x, clientY: y, button: type === 'pointermove' ? -1 : 0, buttons }),
        );
      const measure = (pass: string, k: number, x: number) => {
        if (layer.dataset.cardUp !== 'true') {
          t.notUp.push(`${pass}:${k}`);
          return;
        }
        // The card belongs to this step.
        if (pass === 'hover' ? Math.abs(Number(layer.dataset.cardAnchorX) - x) > 0.5 : layer.dataset.cardTimeUs !== gestures.dataset.scrubUs)
          t.strays.push(`${pass}:${k} at ${round(x)}: card ${layer.dataset.cardTimeUs} at ${layer.dataset.cardAnchorX}, reported ${gestures.dataset.scrubUs}`);
        const r = card.getBoundingClientRect();
        const rel = (part: string) => {
          const q = card.querySelector(`[data-part="${part}"]`)!.getBoundingClientRect();
          return [q.left - r.left, q.top - r.top, q.width, q.height].map(round).join(',');
        };
        t.measurements += 1;
        bump(t.sizes, `${round(r.width)}×${round(r.height)}`);
        bump(t.inners, parts.map(rel).join(' | '));
        bump(t.states, `${layer.dataset.cardInteraction} ${layer.dataset.cardState}`);
        const label = card.querySelector('[data-part="label"]') as HTMLElement;
        const detail = card.querySelector('[data-part="detail"]') as HTMLElement;
        if (label.scrollWidth > label.clientWidth || detail.scrollWidth > detail.clientWidth) t.trimmed += 1;
      };
      const pass = async (name: string, xs: number[], buttons: number) => {
        for (let k = 0; k < xs.length; k++) {
          send('pointermove', xs[k], buttons);
          t.steps += 1;
          // The components react in microtasks; letting those run first puts this frame callback after any the card
          // asked for, so the measurement sees the frame that shows the step.
          for (let i = 0; i < 10; i++) await Promise.resolve();
          await frame();
          measure(name, k, xs[k]);
        }
      };
      if (hover) {
        // Rest at the first place until the card is up, then sweep.
        const xs = places(stepPx / 4);
        send('pointermove', xs[0], 0);
        await new Promise((r) => setTimeout(r, 200));
        await frame();
        await pass('hover', xs, 0);
      }
      // Out and back with the button held, pressed at the left end; back half a step off the way out.
      const out = places(stepPx);
      send('pointerdown', 3, 1);
      await pass('out', out, 1);
      await pass('back', places(stepPx / 2).reverse(), 1);
      // Held still a moment before letting go, so the release has no speed and starts no glide: the card goes now.
      await new Promise((r) => setTimeout(r, 150));
      send('pointerup', places(stepPx / 2)[0], 0);
      await frame();
      t.downAfter = layer.dataset.cardUp === 'false';
      return t;
    },
    { ...o, parts: [...PARTS] },
  );
}

/** Puts a case, model and span in place through the address fragment, and waits for the track to draw it. */
async function switchCase(page: Page, settings: LabSettings, compact: boolean): Promise<void> {
  const hash = formatLabHashWith(settings, { gestures: true, tall: false, wide: false }) + formatCardLabExtras({ compact, gallery: false });
  await page.evaluate(
    async ({ hash, spanUs, model }) => {
      const lab = (window as LabWindow).swTrackLab!;
      // The page was opened on this very case: it is in place already.
      if (location.hash === hash) return;
      const changed = new Promise((r) => window.addEventListener('hashchange', r, { once: true }));
      location.hash = hash;
      if ((await Promise.race([changed.then(() => true), new Promise((r) => setTimeout(() => r(false), 2_000))])) !== true)
        throw new Error(`no hashchange going from ${location.hash} to ${hash}`);
      // The lab puts the case's own view back; wait until the track has it and nothing is under way.
      for (let i = 0; i < 200; i++) {
        await new Promise((r) => requestAnimationFrame(r));
        if (lab.view.spanUs === spanUs && lab.view.model === model && !lab.busy) return;
      }
      throw new Error(`the case did not come up: span ${lab.view.spanUs} (want ${spanUs}), model ${lab.view.model} (want ${model}), busy ${lab.busy}, hash ${location.hash}`);
    },
    { hash: hash.replace(/^#?/, '#'), spanUs: settings.spanUs, model: settings.model },
  );
}

test.describe('the measured check', () => {
  for (const L of SWEEP_LAYOUTS) {
    test(`${L.name} (${L.viewport.width}×${L.viewport.height}): one card size and one inner layout at every step`, async ({ page, browserName }) => {
      test.setTimeout(300_000);
      const began = Date.now();
      const spans = browserName === 'webkit' ? WEBKIT_SPANS : SWEEP_SPANS;
      const cases = browserName === 'webkit' ? WEBKIT_CASES : SWEEP_CASES;
      const total = { steps: 0, measurements: 0, notUp: 0, sizes: {} as Record<string, number>, inners: {} as Record<string, number>, states: {} as Record<string, number>, trimmed: 0 };
      // Steps a finger takes before the drag is past its slop (more than 8 px from the press) show no card, by design.
      const slop = L.pointer === 'touch' ? 8 : 4;
      const withinSlop = new Set<string>();
      for (let k = 0; (k + 1) * L.stepPx <= slop; k++) withinSlop.add(`out:${k}`);
      let sweeps = 0;
      await openLab(page, { pointer: L.pointer }, { compact: L.size === 'compact' }, L.viewport);
      const g = await geo(page);
      expect(g.top + g.height, 'the track is on screen').toBeLessThanOrEqual(L.viewport.height);
      for (const model of SWEEP_MODELS) {
        for (const [spanName, spanUs] of spans) {
          for (const caseId of cases) {
            await switchCase(page, { ...DEFAULT_LAB_SETTINGS, caseId, model, spanUs, pointer: L.pointer }, L.size === 'compact');
            const t = await sweep(page, { hover: L.hover, pointerType: L.pointer, stepPx: L.stepPx });
            const where = `${model} ${spanName} ${caseId}`;
            expect(t.notUp.filter((s) => !withinSlop.has(s)), `${where}: the card was up after every step but those within the slop`).toEqual([]);
            expect(t.measurements, `${where}: one measurement for each step with the card up`).toBe(t.steps - t.notUp.length);
            expect(t.strays, `${where}: every measurement is of its own step`).toEqual([]);
            expect(t.downAfter, `${where}: the card is down after letting go`).toBe(true);
            total.steps += t.steps;
            total.measurements += t.measurements;
            total.notUp += t.notUp.length;
            total.trimmed += t.trimmed;
            for (const key of ['sizes', 'inners', 'states'] as const) for (const [k, n] of Object.entries(t[key])) total[key][k] = (total[key][k] ?? 0) + n;
            sweeps += 1;
          }
        }
      }
      const seconds = Math.round((Date.now() - began) / 1000);
      console.log(
        `${browserName} ${L.name}: ${total.measurements} measurements of ${total.steps} steps (${total.notUp} within the slop) over ${sweeps} sweeps in ${seconds} s; ` +
          `sizes ${JSON.stringify(total.sizes)}; inner layouts ${Object.keys(total.inners).length}; text trimmed ${total.trimmed}; states ${JSON.stringify(total.states)}`,
      );
      expect(total.sizes).toEqual({ [LAYOUT[L.size].size]: total.measurements });
      expect(total.inners).toEqual({ [LAYOUT[L.size].inner]: total.measurements });
      // Between them the sweeps met the states the check is for.
      const states = new Set(Object.keys(total.states).map((k) => k.split(' ')[1]));
      for (const s of ['recorded', 'gap', 'loading', 'live']) expect(states, s).toContain(s);
      // Hovering reaches what a drag is held back from; WebKit's two cases leave out the oldest footage.
      if (L.hover) for (const s of browserName === 'webkit' ? ['future'] : ['future', 'before-oldest']) expect(states, s).toContain(s);
    });
  }
});
