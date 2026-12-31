import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test, type Browser, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info, Item_for_Viewing, Session, Viewing } from '../../src/lib/sw/api';
import { BOX, BOX_COLOUR, boxTier, type BoxCounts, type BoxProbe, type DrawnBoxPlace } from '../../src/lib/sw/box-paint';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// How detection boxes look, in Chrome and WebKit. Every context goes
// through useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so nothing
// outside 127.0.0.1 is contacted.
//
// Two halves. The box lab (/#boxes-lab) draws invented boxes with the media worker's own painter over a drawn two-tone
// background, never a camera picture: its readout and its canvas pixels are read in the page, and its screenshots
// (saved only with SW_BOX_SHOTS set) hold drawn boxes alone. Over real pictures (the fixture server's test analysis and
// a scripted walker), nothing saves, opens or attaches any picture, screenshot, video or canvas export, and no pixel of
// a picture reaches the test: the boxes are read from the view's counters and from the media worker's probe, which
// reads pixels inside the worker (along each box's line, its label tab and its notch, and the same picture drawn again
// without its boxes to compare them with) and sends back only places, yes or no answers and counts.

type LabDrawn = Record<string, { counts: BoxCounts; places: DrawnBoxPlace[]; ratio: number; width: number; height: number }>;
type LabWindow = Window & { swBoxLab?: () => LabDrawn; swBoxLabProbe?: (id: string) => BoxProbe | null };

const PERSON = [...BOX_COLOUR.person];

/** Every box told against the picture alone with its line's ink on every side it read, and its tab's and notch's colour. */
function expectInked(probe: BoxProbe | null, where: string) {
  expect(probe?.reference, `${where}: a reference`).toBe(true);
  for (const box of probe!.boxes) {
    const at = `${where}: ${box.identity}`;
    if (box.ink.length) expect(box.ink.every(Boolean), `${at}: line ${JSON.stringify(box.ink)}`).toBe(true);
    if (box.label) expect(box.labelInk, `${at}: label ${box.label.text}`).toBe(true);
    if (box.notch) expect(box.notchInk, `${at}: notch`).toBe(true);
  }
}

test.describe('the box lab (drawn boxes only)', () => {
  let fixture: RecorderFixture;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(0);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function openLab(browser: Browser, options: Parameters<Browser['newContext']>[0] = {}, query = '') {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1600, height: 1000 }, ...options });
    await useLoopbackApp(context, fixture.origin);
    const page = await context.newPage();
    const problems: string[] = [];
    page.on('pageerror', (error) => problems.push(`page: ${error.message}`));
    page.on('console', (message) => { if (message.type() === 'error') problems.push(`console: ${message.text()}`); });
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname !== '/' && !url.pathname.startsWith('/assets/')) problems.push(`request: ${url.pathname}`);
    });
    await page.goto(`${fixture.origin}/#boxes-lab${query}`);
    await page.waitForFunction(() => Object.keys((window as LabWindow).swBoxLab?.() ?? {}).length === 12);
    const drawn = await page.evaluate(() => (window as LabWindow).swBoxLab!());
    const probe = (id: string) => probeLab(page, id);
    return { context, page, drawn, probe, problems };
  }
  const probeLab = (page: Page, id: string) => page.evaluate((which) => (window as LabWindow).swBoxLabProbe!(which), id);

  for (const ratio of [1, 2]) {
    test(`draws each place at its tier, in class colours, labelled where 480 px show, notched in a framed tile (at ${ratio}×)`, async ({ browser }) => {
      const { context, page, drawn, probe, problems } = await openLab(browser, { deviceScaleFactor: ratio }, '?still-labels=on');
      const expected: Record<string, { tier: string | null; drawn: number; labels: number; notches?: number }> = {
        'camera-360': { tier: 's', drawn: 7, labels: 0 },
        // The parked car's faint label counts with the others.
        'camera-640': { tier: 'm', drawn: 7, labels: 7 },
        'camera-1440': { tier: 'l', drawn: 7, labels: 7 },
        // Zoomed, only what shows is labelled.
        'zoom-2': { tier: 'l', drawn: 7, labels: 5 },
        'zoom-4': { tier: 'l', drawn: 7, labels: 2 },
        'phone-zoom-2': { tier: 'm', drawn: 7, labels: 0 },
        'tile-640': { tier: 'm', drawn: 7, labels: 7 },
        'tile-400': { tier: 's', drawn: 7, labels: 0 },
        'tile-240': { tier: null, drawn: 0, labels: 0 },
        framed: { tier: 'm', drawn: 7, labels: 0, notches: 2 },
        'framed-edge': { tier: 'm', drawn: 2, labels: 0, notches: 1 },
        fades: { tier: 'm', drawn: 2, labels: 2 },
      };
      for (const [id, want] of Object.entries(expected)) {
        const { counts, places } = drawn[id];
        expect({ tier: counts.tier, drawn: counts.drawn, labels: counts.labels, notches: counts.notches }, id)
          .toEqual({ notches: 0, ...want });
        // Every line at its tier's width in the canvas's pixels (a faint one 1 px thinner), at any zoom.
        for (const place of places) {
          const stroke = BOX.stroke[counts.tier!] - (place.alpha < 0.5 && place.identity === 'parked' ? 1 : 0);
          expect(place.line, `${id}: ${place.identity}`).toBeCloseTo(Math.max(1, stroke) * ratio, 9);
        }
        expectInked(await probe(id), id);
      }
      // The words and colours: a number only where two of a class are labelled (the faint parked car among them); a
      // species; a class with no parent.
      const labels = Object.fromEntries(drawn['camera-640'].places.map((place) => [place.identity, place.label?.text ?? null]));
      expect(labels).toEqual({ p1: 'PERSON 1', p2: 'PERSON 2', p3: 'PERSON 3', car: 'VEHICLE 1', parked: 'VEHICLE 2', deer: 'DEER', parcel: 'PACKAGE' });
      const colours = Object.fromEntries(drawn['camera-640'].places.map((place) => [place.identity, place.colour]));
      expect(colours).toEqual({ p1: PERSON, p2: PERSON, p3: PERSON, car: [...BOX_COLOUR.vehicle], parked: [...BOX_COLOUR.vehicle], deer: [...BOX_COLOUR.animal], parcel: [...BOX_COLOUR.unknown] });
      // The person at the top edge: its label cannot go above, so inside its box. The parked car faint and labelled, its
      // tab as faint as its line; the probe above read the tab's pixels at that opacity (`expectInked`), and here at
      // full strength they are not the tab.
      expect(drawn['camera-640'].places.find((place) => place.identity === 'p3')!.label!.side).toBe('inside');
      for (const id of ['camera-640', 'camera-1440', 'tile-640']) {
        expect(drawn[id].places.find((place) => place.identity === 'parked'), id).toMatchObject({ alpha: 0.45, label: { text: 'VEHICLE 2', alpha: 0.45 } });
        const parked = (await probe(id))!.boxes.find((box) => box.identity === 'parked')!;
        expect(parked.labelInk, `${id}: faint label`).toBe(true);
        const full = await page.evaluate((which) => {
          const lab = window as LabWindow;
          const result = lab.swBoxLab!()[which];
          const place = result.places.find((each) => each.identity === 'parked')!;
          const canvas = document.querySelector<HTMLCanvasElement>(`canvas[data-lab="${which}"]`)!;
          const [r, g, b] = canvas.getContext('2d')!.getImageData(place.label!.point[0], place.label!.point[1], 1, 1).data;
          return [r, g, b];
        }, id);
        expect(full, `${id}: not at full strength`).not.toEqual([...BOX_COLOUR.vehicle].slice(0, 3));
      }
      expect(drawn['camera-360'].places.find((place) => place.identity === 'parked')).toMatchObject({ alpha: 0.45, label: null });
      // The framed tile marks the deer, wholly right of its frame, on its right edge, and the person at the top left on
      // its left edge; the parked car, also wholly left of it, is not moving and gets none.
      const notches = Object.fromEntries(drawn.framed.places.map((place) => [place.identity, place.notch?.edge ?? null]));
      expect(notches).toEqual({ p1: null, p2: null, p3: 'left', car: null, parked: null, deer: 'right', parcel: null });
      expect(problems).toEqual([]);
      await context.close();
    });
  }

  for (const ratio of [1, 2]) {
    test(`draws no line or halo inside a framed tile for a box just outside it, only a moving one's notch (at ${ratio}×)`, async ({ browser }) => {
      const { context, page, drawn, problems } = await openLab(browser, { deviceScaleFactor: ratio });
      const places = Object.fromEntries(drawn['framed-edge'].places.map((place) => [place.identity, place]));
      expect([places.mover.outline, places.mover.notch?.edge, places.parked.outline, places.parked.notch]).toEqual([false, 'left', false, null]);
      // The tile shows x 127 to 367 CSS px of the canvas. Every pixel of three columns either side of each edge, over
      // the boxes' rows (outside the notch), is the background, the same as a column far from any box in that row.
      const columns = (edge: number) => Array.from({ length: 6 * ratio }, (_, i) => Math.round(edge * ratio) - 3 * ratio + i);
      const rows = (from: number, to: number) => Array.from({ length: (to - from) * ratio }, (_, i) => Math.round(from * ratio) + i);
      const notch = places.mover.notch!.canvas;
      const read = await page.evaluate(({ checks, clear }) => {
        const canvas = document.querySelector<HTMLCanvasElement>('canvas[data-lab="framed-edge"]')!;
        const context = canvas.getContext('2d')!;
        const pixel = (x: number, y: number) => Array.from(context.getImageData(x, y, 1, 1).data).join();
        return checks.flatMap(({ xs, ys }) => ys.flatMap((y) => xs.filter((x) => pixel(x, y) !== pixel(clear, y)).map((x) => `${x},${y}`)));
      }, {
        checks: [
          { xs: columns(127), ys: rows(96, 184).filter((y) => y < notch[1] - ratio || y > notch[1] + notch[3] + ratio) },
          { xs: columns(367), ys: rows(116, 154) },
        ],
        clear: 240 * ratio,
      });
      expect(read, 'ink beside the crop edges').toEqual([]);
      expect(await probeLab(page, 'framed-edge')).toMatchObject({ boxes: expect.arrayContaining([expect.objectContaining({ identity: 'mover', ink: [], notchInk: true })]) });
      expect(problems).toEqual([]);
      await context.close();
    });
  }

  test('switches the owner’s undecided choices: things not moving, label content, boxes in the grid', async ({ browser }) => {
    const shown = await openLab(browser, {}, '?still=shown&still-labels=on&label=confidence');
    expect(shown.drawn['camera-640'].places.find((place) => place.identity === 'parked')).toMatchObject({ alpha: 1, label: { text: 'VEHICLE 2 95%' } });
    expect(shown.drawn['camera-640'].places.find((place) => place.identity === 'p1')!.label!.text).toBe('PERSON 1 91%');
    await shown.context.close();
    const hidden = await openLab(browser, {}, '?still=hidden&grid=never');
    expect(hidden.drawn['camera-640'].places.map((place) => place.identity)).not.toContain('parked');
    expect(hidden.drawn['tile-640'].counts.drawn).toBe(0);
    expect(hidden.drawn['camera-640'].counts.drawn).toBe(6);
    await hidden.context.close();
    const focused = await openLab(browser, {}, '?focus=p1&selected=1&zone=walkway');
    expect(focused.drawn['camera-360'].places.find((place) => place.identity === 'p1')).toMatchObject({ line: 2.5, label: { text: 'PERSON · 0:08 · walkway' } });
    await focused.context.close();
  });

  test('takes its readouts off the window and lets its drawings go when it closes', async ({ browser }) => {
    const { context, page } = await openLab(browser);
    // A handle kept from before, as a test or a console might: after the lab closes it reads nothing.
    await page.evaluate(() => { (window as LabWindow & { kept?: LabWindow['swBoxLab'] }).kept = (window as LabWindow).swBoxLab; });
    await page.evaluate(() => { location.hash = '#timeline-lab'; });
    await expect(page.locator('[data-boxes-lab]')).toHaveCount(0);
    expect(await page.evaluate(() => {
      const w = window as LabWindow & { kept?: LabWindow['swBoxLab'] };
      return { lab: 'swBoxLab' in w, probe: 'swBoxLabProbe' in w, kept: Object.keys(w.kept?.() ?? {}).length };
    })).toEqual({ lab: false, probe: false, kept: 0 });
    await context.close();
  });

  test('keeps the fades under reduced motion: opacity only, the same as without', async ({ browser }) => {
    const normal = await openLab(browser);
    const reduced = await openLab(browser, { reducedMotion: 'reduce' });
    expect(await reduced.page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches)).toBe(true);
    const alphas = (drawn: LabDrawn) => Object.fromEntries(drawn.fades.places.map((place) => [place.identity, Math.round(place.alpha * 100) / 100]));
    expect(alphas(normal.drawn)).toEqual({ arriving: 0.5, leaving: 0.5 });
    expect(alphas(reduced.drawn)).toEqual(alphas(normal.drawn));
    expectInked(await reduced.probe('fades'), 'fades, reduced motion');
    await normal.context.close();
    await reduced.context.close();
  });

  test('saves screenshots of the lab at 360, 640 and 1440 px and a framed tile, day, night and snow (drawn boxes only)', async ({ browser, browserName }) => {
    const dir = process.env.SW_BOX_SHOTS;
    test.skip(!dir, 'set SW_BOX_SHOTS to a directory to save the lab screenshots');
    await mkdir(dir!, { recursive: true });
    for (const light of ['day', 'night', 'snow']) {
      const { context, page } = await openLab(browser, { deviceScaleFactor: 2 }, `?light=${light}`);
      for (const id of ['camera-360', 'camera-640', 'camera-1440', 'framed', 'tile-400', 'zoom-4', 'fades']) {
        await page.locator(`[data-lab-view="${id}"]`).screenshot({ path: join(dir!, `${browserName}-${light}-${id}.png`) });
      }
      await context.close();
    }
  });
});

const SEC = 1_000_000;
type Place = [number, number, number, number];
/** A walker that moves to and fro across the left of the picture, so it is never "not moving". */
const WALKER: Place = [0.04, 0.35, 0.1, 0.3];

function walker(t0: number): ScriptedBox[] {
  const other: Place = [WALKER[0] + 0.1, WALKER[1], WALKER[2], WALKER[3]];
  return Array.from({ length: 40 }, (_, i) => ({ from_us: t0 + i * 20 * SEC, to_us: t0 + (i + 1) * 20 * SEC, from: i % 2 ? other : WALKER, to: i % 2 ? WALKER : other }));
}

type TestWindow = Window & {
  swCameraProbe?: (lane: 'live' | 'recorded') => Promise<BoxProbe | null>;
  swCameraZoom?: () => { level: number; zoomed: boolean };
  swGridProbe?: (cameraId: string) => Promise<BoxProbe | null>;
  swGridPictures?: () => { cameras: Record<string, { stats: LiveStats | null }> };
};

/** The tier a probe's canvas draws at, from the width its whole picture is drawn at in CSS px. */
const tierOf = (p: BoxProbe) => boxTier(p.width / p.ratio / (p.view?.w ?? 1));

/**
 * Polls `read` until a probe has the walker drawn in the person colour with its label as `label` says, its line's and
 * label's ink found; returns it. A grid tile keeps no decoded picture to compare with (`inked` false): there only where
 * the walker was drawn, its colour, line and label are read.
 */
async function walkerDrawn(page: Page, read: () => Promise<BoxProbe | null>, label: boolean, message: string, timeout = 30_000, inked = true) {
  let last: BoxProbe | null = null;
  const good = (p: BoxProbe | null) => {
    if (!p || (inked && !p.reference)) return false;
    const box = p.boxes.find((place) => place.colour.join() === PERSON.join() && (!inked || (place.ink.length >= 2 && place.ink.every(Boolean))));
    return !!box && (label ? !!box.label && (!inked || box.labelInk === true) : box.label === null);
  };
  for (const until = Date.now() + timeout; Date.now() < until && !good(last); await page.waitForTimeout(150)) last = await read();
  expect(good(last), `${message}: last probe ${JSON.stringify(last)}`).toBe(true);
  return last!;
}

/** The camera screen's timeline readout: its coverage and where its view is. */
type Timeline = { runsInView: number; inFlight: number; status: string; view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number } };
const timeline = (page: Page) => page.evaluate(() => (window as Window & { swCameraTimeline?: () => Timeline }).swCameraTimeline?.() ?? null);

/** Drags the timeline's track so the playhead lands at `targetUs`, as camera-playback.spec does, and lets go. */
async function dragTo(page: Page, targetUs: number) {
  const t = (await timeline(page))!;
  const dx = ((t.view.playheadUs - targetUs) * t.view.widthPx) / t.view.spanUs;
  const box = (await page.locator('[data-camera-dock] .sw-gestures').boundingBox())!;
  const x = box.x + box.width * (dx > 0 ? 0.15 : 0.85);
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  for (let i = 1; i <= 12; i++) await page.mouse.move(x + (dx * i) / 12, y);
  await page.waitForTimeout(150);
  await page.mouse.up();
}

/** One read of the recorded lane while checking playback: the screen's state, the picture's time and its walker box. */
type PlayRead = { kind: string; ptsUs: number | null; boxes: number; walker: boolean };

/**
 * Reads the screen's playback state and the recorded lane's probe every 100 ms until `count` pictures in a row, each
 * newer than the last, were read while the screen said it was playing, each with the walker drawn in the person colour,
 * labelled, its line's and label's ink found. Fails with every read when that does not happen in `timeout`.
 */
async function playingWithBoxes(page: Page, read: () => Promise<BoxProbe | null>, count = 5, timeout = 30_000) {
  const reads: PlayRead[] = [];
  let run: BoxProbe[] = [];
  for (const until = Date.now() + timeout; Date.now() < until && run.length < count; await page.waitForTimeout(100)) {
    const kind = (await page.locator('[data-camera-screen]').getAttribute('data-playback')) ?? '';
    const p = await read();
    const box = p?.boxes.find((place) => place.colour.join() === PERSON.join());
    const walker = !!p?.reference && !!box && box.ink.length >= 2 && box.ink.every(Boolean) && !!box.label && box.labelInk === true;
    const last = reads[reads.length - 1];
    reads.push({ kind, ptsUs: p?.ptsUs ?? null, boxes: p?.boxes.length ?? 0, walker });
    if (p && last?.ptsUs === p.ptsUs) continue;
    const newer = !!p && p.ptsUs !== null && (run.length === 0 || p.ptsUs > run[run.length - 1].ptsUs!);
    run = kind === 'playing' && walker && newer ? [...run, p!] : [];
  }
  expect(run.length, `recorded pictures playing with the walker's box: ${JSON.stringify(reads)}`).toBe(count);
  return run[run.length - 1];
}

test.describe('boxes over pictures', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let ids: string[];
  let t0 = 0;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4, 'h264', false, false, false, { analysis: true });
    cookie = await fixture.sessionCookie();
    ids = fixture.cameras.map(({ id }) => id);
    t0 = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis(walker(t0));
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(browser: Browser, options: Parameters<Browser['newContext']>[0] = {}): Promise<{ context: BrowserContext; page: Page; errors: string[] }> {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, ...options });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
    return { context, page, errors };
  }

  const cameraProbe = (page: Page, lane: 'live' | 'recorded' = 'live') => () => page.evaluate((which) => (window as TestWindow).swCameraProbe?.(which) ?? null, lane);

  test('the camera view draws the walker in the person colour, labelled, at its tier from 1440 px to a phone, and zoomed 2× and 4×', async ({ browser }) => {
    test.setTimeout(150_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    // Large: the picture is drawn 1280 px or wider in a 1440 px window.
    const large = await walkerDrawn(page, cameraProbe(page), true, 'live at 1440 px');
    expect(tierOf(large)).toBe('l');
    expect(large.boxes.find((box) => box.label)!).toMatchObject({ line: 2.5, label: { text: 'PERSON' } });

    // Whole from here, so there is black beside the picture for the pointer to rest on.
    await page.keyboard.press('w');
    // Zoomed with Ctrl + wheel, to at least 2× and then at least 4×. Lines stay at the tier's screen width; the box grows
    // with the zoom. The walker goes between x 0.04 and 0.24 of the picture, so the zoom is anchored 2% in from the
    // picture's left edge: the view then starts by x 0.015 and at 4.22× still reaches x 0.25, keeping both of the box's
    // vertical sides on screen, which the probe reads. Before each read the pointer goes off the picture, so the box's
    // focus tint never changes the samples inside its line.
    type Readout = { level: number; box: { left: number; top: number; width: number; height: number } };
    const zoomOf = () => page.evaluate(() => (window as TestWindow).swCameraZoom!() as unknown as Readout);
    // Off the picture altogether: zoomed in, the walker's box can cover the whole window, so a
    // corner of it is no longer off the box. Below the picture's box where there is room, otherwise above it.
    const offPicture = async () => {
      const { box } = await zoomOf();
      const height = page.viewportSize()!.height;
      const below = box.top + box.height + 4;
      const y = below < height - 1 ? below : box.top - 4;
      expect(y, 'room off the picture').toBeGreaterThan(0);
      await page.mouse.move(box.left + box.width / 2, y);
    };
    await expect.poll(async () => (await zoomOf()).box.left).toBe(0);
    const z0 = await zoomOf();
    for (const least of [2, 4]) {
      await page.mouse.move(z0.box.left + z0.box.width * 0.02, z0.box.top + z0.box.height * 0.5);
      await page.keyboard.down('Control');
      for (let i = 0; i < 20 && (await zoomOf()).level < least; i++) {
        await page.mouse.wheel(0, -100);
        await page.waitForTimeout(60);
      }
      await page.keyboard.up('Control');
      await offPicture();
      await page.waitForTimeout(500);
      const level = (await zoomOf()).level;
      expect(level, 'zoomed').toBeGreaterThanOrEqual(least);
      const zoomed = await walkerDrawn(page, async () => {
        const p = await cameraProbe(page)();
        return p?.view && Math.abs(p.view.w - 1 / level) < 1e-6 ? p : null;
      }, true, `live zoomed ${level.toFixed(2)}×`);
      expect(tierOf(zoomed)).toBe('l');
      const box = zoomed.boxes.find((place) => place.label)!;
      expect(box.line).toBe(2.5);
      const v = zoomed.view!;
      // Placed through the view, within the snapping's half pixel (and the minimum size, far below this box).
      expect(Math.abs(box.canvas[2] - box.picture[2] / v.w * zoomed.width)).toBeLessThan(1.5);
    }
    await page.keyboard.press('Escape');
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraZoom!().zoomed)).toBe(false);

    // A 390 px phone: small, a 1.5 px line, no label; zoomed 2×, medium (2 px) and still no label (390 px show).
    await page.setViewportSize({ width: 390, height: 844 });
    const phone = await walkerDrawn(page, async () => {
      const p = await cameraProbe(page)();
      return p && p.view === null && p.width / p.ratio <= 400 ? p : null;
    }, false, 'live on a phone');
    expect(tierOf(phone)).toBe('s');
    expect(phone.boxes.find((box) => box.colour.join() === PERSON.join())!.line).toBe(1.5);
    const z1 = await zoomOf();
    await page.mouse.move(z1.box.left + z1.box.width * 0.14, z1.box.top + z1.box.height * 0.5);
    await page.keyboard.down('Control');
    for (let i = 0; i < 20 && (await zoomOf()).level < 2; i++) {
      await page.mouse.wheel(0, -100);
      await page.waitForTimeout(60);
    }
    await page.keyboard.up('Control');
    await offPicture();
    const phoneZoomed = await walkerDrawn(page, async () => {
      const p = await cameraProbe(page)();
      return p && tierOf(p) === 'm' ? p : null;
    }, false, 'live on a phone, zoomed');
    expect(phoneZoomed.boxes.find((box) => box.colour.join() === PERSON.join())!.line).toBe(2);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('recorded playback draws the walker the same way while it plays: person colour, labelled, on pictures that move on', async ({ browser }) => {
    test.setTimeout(150_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await walkerDrawn(page, cameraProbe(page), true, 'live first');
    // Far enough behind live that play at 1× does not catch up and follow into live while it is read: the walker's
    // samples start at t0, and the drag goes 15 s into them with at least 25 s of footage after. Not a pause from live:
    // that lands about a second back, where the store has not yet written the samples when the recorded lane reads
    // them, and a paused lane does not read again, so that picture has no box (a server matter).
    const target = t0 + 15 * SEC;
    await expect.poll(async () => (await fixture.api<Info>('GET', '/info')).value.now_us - target, { timeout: 60_000, intervals: [1_000] })
      .toBeGreaterThan(25 * SEC);
    // The timeline zoomed in all the way (End on its slider), so the drag moves seconds rather than minutes per pixel.
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect.poll(async () => {
      const t = await timeline(page);
      return t !== null && t.view.spanUs < 600 * SEC && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
    }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
    await dragTo(page, target);
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press(' ');
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    const recorded = await playingWithBoxes(page, cameraProbe(page, 'recorded'));
    expect(['m', 'l']).toContain(tierOf(recorded));
    expect(recorded.ptsUs! - target, 'played on from the seek, behind live').toBeLessThan(25 * SEC);
    expect(errors).toEqual([]);
    await context.close();
  });

  /** Replaces fields of the server's Viewing, as an admin on another device would. */
  async function setViewing(change: Partial<Viewing>) {
    const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...current.value.value, ...change }, { 'If-Match': current.etag ?? '' });
  }

  /**
   * Opens the camera, drags its timeline 15 s into the walker's footage and leaves it paused there, the walker drawn
   * and labelled on the recorded picture; returns that picture's probe.
   */
  async function pausedOnWalker(page: Page) {
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await walkerDrawn(page, cameraProbe(page), true, 'live first');
    const target = t0 + 15 * SEC;
    await expect.poll(async () => (await fixture.api<Info>('GET', '/info')).value.now_us - target, { timeout: 60_000, intervals: [1_000] })
      .toBeGreaterThan(25 * SEC);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect.poll(async () => {
      const t = await timeline(page);
      return t !== null && t.view.spanUs < 600 * SEC && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
    }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
    await dragTo(page, target);
    const screen = page.locator('[data-camera-screen]');
    await expect(screen).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    // The picture a seek lands on is shown before its lane has read the tracks, and a paused lane reads nothing more:
    // played for a moment, the lane has them, and pausing keeps a picture with the walker on it.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press(' ');
    await expect(screen).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    await playingWithBoxes(page, cameraProbe(page, 'recorded'), 2);
    await page.keyboard.press(' ');
    await expect(screen).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    return walkerDrawn(page, cameraProbe(page, 'recorded'), true, 'the paused picture');
  }

  /** The walker's label on the paused picture, while it is still that picture: null once another picture shows. */
  const pausedLabel = (page: Page, ptsUs: number | null) => async () => {
    const p = await cameraProbe(page, 'recorded')();
    if (!p || p.ptsUs !== ptsUs) return null;
    return p.boxes.find((box) => box.colour.join() === PERSON.join())?.label?.text ?? null;
  };

  test('a change to /viewing redraws the boxes of a paused picture', async ({ browser }) => {
    test.setTimeout(150_000);
    await setViewing({ labels: 'class', not_moving: 'faint', tile_boxes: 'from_320' });
    const { context, page, errors } = await open(browser);
    const paused = await pausedOnWalker(page);
    const label = pausedLabel(page, paused.ptsUs);
    expect(await label()).toBe('PERSON');

    // Labels with the confidence, from the server: the same picture is drawn again with them, still paused.
    await setViewing({ labels: 'class_confidence' });
    await expect.poll(label, { timeout: 10_000 }).toMatch(/^PERSON \d+%$/);
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-playback', 'paused');
    await setViewing({ labels: 'class' });
    await expect.poll(label, { timeout: 10_000 }).toBe('PERSON');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('grid tiles: boxes without labels from 320 px (labels from 480 px), none below, and a framed tile notches the walker outside its frame', async ({ browser }) => {
    test.setTimeout(180_000);
    const { context, page, errors } = await open(browser);
    const tileBoxes = (id: string) => page.evaluate((camera) => (window as TestWindow).swGridPictures?.().cameras[camera]?.stats?.boxes ?? null, id);
    const tileWidth = (id: string) => page.locator(`a.tile[data-camera="${id}"]`).evaluate((tile) => tile.getBoundingClientRect().width);
    const gridProbe = (id: string) => () => page.evaluate((camera) => (window as TestWindow).swGridProbe?.(camera) ?? null, id);

    // 1440 × 900, four cameras: tiles about 700 px wide, medium, labelled.
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    expect(await tileWidth(ids[0])).toBeGreaterThan(480);
    const wide = await walkerDrawn(page, gridProbe(ids[0]), true, 'a tile over 480 px', 30_000, false);
    expect(tierOf(wide)).toBe('m');

    // A window whose tiles are between 320 and 480 px, and low enough that the pictures covering them are too: boxes, no labels.
    await page.setViewportSize({ width: 900, height: 550 });
    await expect.poll(() => tileWidth(ids[0])).toBeLessThan(480);
    expect(await tileWidth(ids[0])).toBeGreaterThanOrEqual(320);
    const small = await walkerDrawn(page, gridProbe(ids[0]), false, 'a tile between 320 and 480 px', 30_000, false);
    expect(tierOf(small)).toBe('s');

    // Tiles and pictures under 320 px: no boxes at all (the class chip does the job).
    await page.setViewportSize({ width: 600, height: 390 });
    await expect.poll(() => tileWidth(ids[0])).toBeLessThan(320);
    await expect.poll(async () => {
      const boxes = await tileBoxes(ids[0]);
      return boxes && boxes.ptsUs !== null ? { drawn: boxes.drawn, tier: boxes.tier } : null;
    }, { timeout: 20_000 }).toEqual({ drawn: 0, tier: null });

    // A 1×2 framed tile, centred: it shows the middle of the picture; the walker, at the left, is wholly outside.
    await page.setViewportSize({ width: 1440, height: 900 });
    const installation = (await fixture.api<Info>('GET', '/info')).value.id;
    const user = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as Session).user_id);
    const [one, two, three, four] = ids;
    const layout = { v: 1, cols: 3, order: [one, two, three, four], spans: { [one]: [2, 2], [two]: [1, 2] }, frames: {} };
    await page.evaluate(([key, value]) => localStorage.setItem(key, value), [`sw.grid.${installation}.${user}`, JSON.stringify(layout)] as const);
    await page.reload();
    await expect(page.locator(`a.tile[data-camera="${two}"]`)).toHaveAttribute('data-span', '1×2');
    let framed: BoxProbe | null = null;
    const notched = (p: BoxProbe | null) => !!p && p.boxes.some((box) => box.colour.join() === PERSON.join() && box.notch?.edge === 'left' && box.label === null);
    for (const until = Date.now() + 40_000; Date.now() < until && !notched(framed); await page.waitForTimeout(150)) framed = await gridProbe(two)();
    expect(notched(framed), `the framed tile's notch: last probe ${JSON.stringify(framed)}`).toBe(true);
    expect((await tileBoxes(two))?.labels).toBe(0);
    await page.evaluate((key) => localStorage.removeItem(key), `sw.grid.${installation}.${user}`);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('under reduced motion the boxes still follow the picture, in their colours and labelled', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser, { reducedMotion: 'reduce' });
    expect(await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches)).toBe(true);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    const first = await walkerDrawn(page, cameraProbe(page), true, 'live, reduced motion');
    // The box moves with the walker from picture to picture: its place changes while the picture plays.
    const placeOf = (p: BoxProbe) => p.boxes.find((box) => box.label)!.picture[0];
    await expect.poll(async () => {
      const next = await cameraProbe(page)();
      const box = next?.boxes.find((place) => place.label);
      return box ? Math.abs(box.picture[0] - placeOf(first)) > 0.002 : false;
    }, { timeout: 20_000 }).toBe(true);
    expect(errors).toEqual([]);
    await context.close();
  });
});
