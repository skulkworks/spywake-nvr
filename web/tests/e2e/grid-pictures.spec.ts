import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info, Session } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import { cropRect } from '../../src/ui/grid';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { frameRefused } from './sample-stills';

// Live pictures in the grid's tiles, against a recorder with simulated cameras. Every context goes through
// useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so nothing outside
// 127.0.0.1 is contacted. Nothing here saves, opens or attaches a picture of a tile: every assertion is on numbers
// read in the page (the pipeline's own counters, element identity, geometry, and pixel statistics computed in the page).

type Tile = { started: boolean; startedAt: number | null; paused: boolean; inView: boolean; pictured: boolean; stats: LiveStats | null };
type Readout = { cameras: Record<string, Tile>; pageWorkMs: number };

/** The pipeline's counters for every tile, by camera name, or null without pictures (signed out, another screen). */
async function readout(page: Page): Promise<Record<string, Tile> | null> {
  return page.evaluate(() => {
    const read = (window as Window & { swGridPictures?: () => Readout }).swGridPictures;
    if (!read) return null;
    const { cameras } = read();
    const named: Record<string, Tile> = {};
    for (const [id, tile] of Object.entries(cameras)) {
      // From its label: a tile has no name of its own on it while the camera's text is shown.
      const name = document.querySelector(`a.tile[data-camera="${id}"]`)?.getAttribute('aria-label')?.split(',')[0] ?? id;
      named[name] = tile;
    }
    return named;
  });
}

async function drawn(page: Page): Promise<Record<string, number>> {
  const tiles = (await readout(page)) ?? {};
  return Object.fromEntries(Object.entries(tiles).map(([name, tile]) => [name, tile.stats?.drawn ?? 0]));
}

/** Each tile's pictures received, decoded and drawn, by camera name: all three stand still for a tile doing no work. */
async function work(page: Page): Promise<Record<string, { received: number; decoded: number; drawn: number }>> {
  const tiles = (await readout(page)) ?? {};
  return Object.fromEntries(Object.entries(tiles).map(([name, tile]) =>
    [name, { received: tile.stats?.received ?? 0, decoded: tile.stats?.decoded ?? 0, drawn: tile.stats?.drawn ?? 0 }]));
}

const names = (count: number, from = 1) => Array.from({ length: count }, (_, index) => `Camera ${index + from}`);

/**
 * For each named tile, pixel statistics of its canvas computed in the page: the canvas is drawn into a 32 × 18
 * canvas twice, a second apart, and only the spread of grey levels in each and the mean change between them leave
 * the page. A blank or frozen canvas has a spread or a change of zero.
 */
async function pixelChange(page: Page, tiles: readonly string[]) {
  return page.evaluate(async (tiles) => {
    const canvases = tiles.map((name) => [...document.querySelectorAll('a.tile')]
      .find((tile) => tile.querySelector('.name')?.textContent === name)?.querySelector('canvas') ?? null);
    const sample = () => canvases.map((canvas) => {
      if (!canvas) return null;
      const small = document.createElement('canvas');
      small.width = 32;
      small.height = 18;
      const context = small.getContext('2d', { willReadFrequently: true })!;
      context.drawImage(canvas, 0, 0, small.width, small.height);
      const data = context.getImageData(0, 0, small.width, small.height).data;
      const grey: number[] = [];
      for (let i = 0; i < data.length; i += 4) grey.push((data[i] + data[i + 1] + data[i + 2]) / 3);
      return grey;
    });
    // WebKit's first read of a canvas handed to a worker can come back blank; the second is the picture.
    sample();
    await new Promise((done) => setTimeout(done, 100));
    const before = sample();
    await new Promise((done) => setTimeout(done, 1_000));
    const after = sample();
    return tiles.map((name, index) => {
      const a = before[index], b = after[index];
      if (!a || !b) return { name, spread: 0, change: 0 };
      const spread = Math.min(Math.max(...a) - Math.min(...a), Math.max(...b) - Math.min(...b));
      const change = a.reduce((sum, value, i) => sum + Math.abs(value - b[i]), 0) / a.length;
      return { name, spread: Math.round(spread), change: Math.round(change * 100) / 100 };
    });
  }, tiles);
}

/**
 * Collects content-policy violations, page errors and console errors from before the first page load. Only the
 * failed requests a test expects, and only from the server's API, are let through. `closedMedia` names the browser
 * whose message for a closed media socket may appear once while the test is away from the grid (`away`).
 */
async function watchPolicy(page: Page, expected: { origin: string; statuses: readonly number[]; closedMedia?: string } = { origin: '', statuses: [] }) {
  const errors: string[] = [];
  // WebKit says this when the page closes a media socket and the server does not answer the close frame (on the
  // server's list). Let through at most once, in the browser named, and only between leaving the grid and coming back.
  let away = false;
  let closedAllowed = expected.closedMedia === 'webkit' ? 1 : 0;
  page.on('console', (message) => {
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(message.text());
    const allowed = failed !== null && expected.statuses.includes(Number(failed[1])) && message.location().url.startsWith(expected.origin + '/v0/')
      // A waiting tile asks for the camera's recent frame, and there may be none yet.
      || frameRefused(message.text(), message.location().url);
    const text = message.text();
    const closed = text.startsWith(`WebSocket connection to '${expected.origin.replace(/^https:/, 'wss:')}/v0/media?`) &&
      text.endsWith("' failed: The network connection was lost.");
    if (message.type() !== 'error' || allowed) return;
    if (closed && away && closedAllowed > 0) closedAllowed--;
    else errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const check = async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
  /** Marks the time from leaving the grid (true) to being back on it (false). */
  return Object.assign(check, { away: (value: boolean) => { away = value; } });
}

/** Every live media socket the page opens (from its media worker), and whether it is still open. */
function watchMedia(page: Page) {
  const sockets: { url: string; closed: () => boolean }[] = [];
  page.on('websocket', (socket) => { if (socket.url().includes('/v0/media')) sockets.push({ url: socket.url(), closed: () => socket.isClosed() }); });
  return () => sockets.filter((socket) => !socket.closed()).map((socket) => socket.url);
}

/** How many live connections `urls` are, up to three; each has a number of its own under the window's one instance. */
function connections(urls: string[]) {
  const asked = urls.map((url) => new URL(url).searchParams);
  expect(new Set(asked.map((query) => query.get('instance'))).size).toBe(1);
  expect(new Set(asked.map((query) => query.get('connection') ?? '1')).size).toBe(asked.length);
  expect(asked.length).toBeLessThanOrEqual(3);
  return asked.length;
}

/**
 * Every camera the page asks the server for on a live media socket, in order: the lanes in a socket's first
 * subscription (in its address) and in each `subscribe` it sends after.
 */
function watchSubscriptions(page: Page) {
  const asked: string[] = [];
  const lanes = (value: unknown) => {
    const list = (value as { lanes?: { camera_id?: string }[] } | null)?.lanes ?? [];
    for (const lane of list) if (lane.camera_id) asked.push(lane.camera_id);
  };
  page.on('websocket', (socket) => {
    if (!socket.url().includes('/v0/media')) return;
    const initial = new URL(socket.url()).searchParams.get('initial');
    if (initial) lanes(JSON.parse(initial));
    socket.on('framesent', ({ payload }) => {
      if (typeof payload !== 'string') return;
      const message = JSON.parse(payload) as { type?: string };
      if (message.type === 'subscribe') lanes(message);
    });
  });
  return () => [...asked];
}

/** The tiles in the order drawn, with each tile's box, its canvas's and its whole picture's (in CSS px) and the device pixel ratio. */
function geometry(page: Page) {
  return page.evaluate(() => {
    const area = document.querySelector('[data-grid-area]')!.getBoundingClientRect();
    return {
      ratio: devicePixelRatio,
      area: { x: area.x, y: area.y, w: area.width, h: area.height },
      tiles: [...document.querySelectorAll<HTMLElement>('a.tile')].map((tile) => {
        const t = tile.getBoundingClientRect();
        const c = tile.querySelector('canvas')?.getBoundingClientRect();
        const [left, top, width, height] = tile.querySelector<HTMLElement>('.frame')!.dataset.picture!.split(' ').map(Number);
        return {
          id: tile.dataset.camera!, name: tile.querySelector('.name')!.textContent!, span: tile.dataset.span!,
          tile: { x: t.x, y: t.y, w: t.width, h: t.height },
          canvas: c ? { x: c.x, y: c.y, w: c.width, h: c.height } : null,
          picture: { x: t.x + left, y: t.y + top, w: width, h: height },
        };
      }),
    };
  });
}

/** Keeps each named tile's canvas element in the page, to find later whether it is still the same one. */
async function tagCanvases(page: Page) {
  await page.evaluate(() => {
    const w = window as Window & { __canvases?: Map<string, Element> };
    w.__canvases = new Map([...document.querySelectorAll('a.tile')].map((tile) => [tile.querySelector('.name')!.textContent!, tile.querySelector('canvas')!]));
  });
}

/** For each tile tagged by `tagCanvases`: true while its canvas is the same element, false once it is another or gone. */
function sameCanvases(page: Page): Promise<Record<string, boolean>> {
  return page.evaluate(() => {
    const tagged = (window as Window & { __canvases?: Map<string, Element> }).__canvases!;
    const now = new Map([...document.querySelectorAll('a.tile')].map((tile) => [tile.querySelector('.name')!.textContent!, tile.querySelector('canvas')]));
    return Object.fromEntries([...tagged].map(([name, canvas]) => [name, now.get(name) === canvas]));
  });
}

/** Waits until every named tile has drawn at least `count` pictures more than in `since` (or than nothing). */
async function drawing(page: Page, tiles: readonly string[], since: Record<string, number> = {}, count = 5, timeout = 20_000) {
  await expect.poll(async () => {
    const now = await drawn(page);
    return tiles.filter((name) => (now[name] ?? 0) - (since[name] ?? 0) < count);
  }, { timeout, message: `tiles not drawing: ${tiles.join(', ')}` }).toEqual([]);
}

/** Starts reading every tile's picture counter in the page, by camera ID, every 50 ms (the worker reports every 100 ms). */
async function startCounting(page: Page) {
  await page.evaluate(() => {
    const w = window as Window & { __counts?: { t: number; drawn: Record<string, number> }[]; __counter?: ReturnType<typeof setInterval>; swGridPictures?: () => Readout };
    w.__counts = [];
    w.__counter = setInterval(() => {
      const read = w.swGridPictures?.();
      if (!read) return;
      const drawn: Record<string, number> = {};
      for (const [id, tile] of Object.entries(read.cameras)) drawn[id] = tile.stats?.drawn ?? 0;
      w.__counts!.push({ t: performance.now(), drawn });
    }, 50);
  });
}

/** Stops counting; for each tile (by camera ID), how much its counter rose and the longest time it stood still meanwhile. */
function stopCounting(page: Page, tiles: readonly string[]) {
  return page.evaluate((tiles) => {
    const w = window as Window & { __counts?: { t: number; drawn: Record<string, number> }[]; __counter?: ReturnType<typeof setInterval> };
    clearInterval(w.__counter);
    const rows = w.__counts!.filter((row) => tiles.every((name) => name in row.drawn));
    return Object.fromEntries(tiles.map((name) => {
      let still = 0;
      let since = rows[0]?.t ?? 0;
      for (let index = 1; index < rows.length; index++) {
        if (rows[index].drawn[name] > rows[index - 1].drawn[name]) since = rows[index].t;
        still = Math.max(still, rows[index].t - since);
      }
      const rise = rows.length ? rows[rows.length - 1].drawn[name] - rows[0].drawn[name] : 0;
      return [name, { rise, stillMs: Math.round(still), samples: rows.length }];
    }));
  }, tiles);
}

type Counted = Record<string, { rise: number; stillMs: number; samples: number }>;

/** Each tile's counter rose through the whole window and never stood still for as long as a second. */
function expectSteady(counted: Counted, ids: readonly string[], where: string) {
  for (const id of ids) {
    expect(counted[id].samples, `${id} ${where}: samples`).toBeGreaterThan(5);
    expect(counted[id].rise, `${id} ${where}: pictures drawn`).toBeGreaterThan(5);
    expect(counted[id].stillMs, `${id} ${where}: longest time without a new picture`).toBeLessThan(1_000);
  }
}

/** Sets document.hidden and visibilityState as a hidden or shown tab has them, and says so to the page's listeners. */
async function setHidden(page: Page, hidden: boolean) {
  await page.evaluate((hidden) => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => hidden ? 'hidden' : 'visible' });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
}

/** Records, per tile, whether the sheen was seen and what it was when the canvas first showed, from the first load. */
async function watchSheen(context: BrowserContext) {
  await context.addInitScript(() => {
    type History = { sheenSeen: boolean; shown: boolean; sheenWhenShown: boolean | null; sheenAfterShown: boolean };
    const history: Record<string, History> = {};
    (window as Window & { __sheen?: Record<string, History> }).__sheen = history;
    const visit = (tile: HTMLElement) => {
      const id = tile.dataset.camera;
      if (!id) return;
      const entry = history[id] ??= { sheenSeen: false, shown: false, sheenWhenShown: null, sheenAfterShown: false };
      const sheen = tile.classList.contains('waiting');
      const shown = tile.querySelector('canvas')?.classList.contains('shown') ?? false;
      if (sheen && !entry.shown) entry.sheenSeen = true;
      if (shown && !entry.shown) { entry.shown = true; entry.sheenWhenShown = sheen; }
      else if (entry.shown && sheen) entry.sheenAfterShown = true;
    };
    new MutationObserver((records) => {
      for (const record of records) {
        const target = record.target instanceof HTMLElement ? record.target : null;
        const tile = target?.closest<HTMLElement>('a.tile');
        if (tile) visit(tile);
        for (const node of record.addedNodes) if (node instanceof HTMLElement) node.querySelectorAll<HTMLElement>('a.tile').forEach(visit);
      }
    }).observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ['class'] });
  });
}

/** The size of the cameras' sub stream as the recorder probed it, by camera name. */
async function subSizes(fixture: RecorderFixture) {
  type Probe = { width?: number | null; height?: number | null };
  const status = await fixture.api<{ cameras: { id: string; value: { streams: { sub: { probe: Probe } } } }[] }>('GET', '/status');
  return new Map(fixture.cameras.map((camera) => {
    const probe = status.value.cameras.find((item) => item.id === camera.id)?.value.streams.sub.probe;
    return [camera.name, { width: probe?.width ?? 0, height: probe?.height ?? 0 }];
  }));
}

/** Main or sub, as the existing rule (`chooseStream`) picks for a picture drawn at `size` device pixels over `sub`. */
const expectedStream = (size: { width: number; height: number }, sub: { width: number; height: number }) =>
  sub.width >= size.width && sub.height >= size.height ? 'sub' : 'main';

test.describe('pictures in four tiles', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let installation: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4);
    installation = (await fixture.api<Info>('GET', '/info')).value.id;
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize({ width: 1440, height: 900 });
  }

  test('every tile draws its live picture, started together in the order drawn, and its sheen goes after its first picture', async ({ context, page }) => {
    await open(context, page);
    await watchSheen(context);
    const policy = await watchPolicy(page);
    const media = watchMedia(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await drawing(page, names(4), {}, 5, 30_000);

    // The counters rise over a second: `drawn` counts pictures decoded and painted on the tile's canvas, so a blank
    // canvas cannot raise it. The pixels say the same from the canvas itself: a spread of grey levels and a change.
    const t0 = await drawn(page);
    await page.waitForTimeout(1_000);
    const t1 = await drawn(page);
    for (const name of names(4)) expect(t1[name] - t0[name], name).toBeGreaterThan(5);
    for (const { name, spread, change } of await pixelChange(page, names(4))) {
      expect(spread, `${name}: the picture has detail`).toBeGreaterThan(24);
      expect(change, `${name}: the picture moves`).toBeGreaterThan(0.1);
    }

    // Each canvas is shown and its frame's sheen has stopped; the sheen ran before the first picture and never came back.
    const tiles = await readout(page);
    for (const name of names(4)) expect(tiles![name], name).toMatchObject({ started: true, paused: false, inView: true, pictured: true });
    await expect(page.locator('a.tile canvas.shown')).toHaveCount(4);
    await expect(page.locator('a.tile.waiting')).toHaveCount(0);
    expect(await page.locator('a.tile .frame').evaluateAll((frames) => frames.map((frame) => getComputedStyle(frame).animationName))).toEqual(['none', 'none', 'none', 'none']);
    const sheen = await page.evaluate(() => (window as Window & { __sheen?: Record<string, unknown> }).__sheen!);
    const ids = (await geometry(page)).tiles.map((tile) => tile.id);
    for (const id of ids) expect(sheen[id], id).toEqual({ sheenSeen: true, shown: true, sheenWhenShown: false, sheenAfterShown: false });

    // Started together, in the order drawn: their cameras are asked for in one request.
    const startedAt = await page.evaluate((ids) => {
      const read = (window as Window & { swGridPictures?: () => Readout }).swGridPictures!;
      return ids.map((id) => read().cameras[id].startedAt!);
    }, ids);
    for (let index = 1; index < startedAt.length; index++) expect(startedAt[index]).toBeGreaterThanOrEqual(startedAt[index - 1]);
    expect(startedAt.at(-1)! - startedAt[0]).toBeLessThan(60);

    // At most three media connections for the whole grid, under one instance; the canvas never takes pointer events or focus, and the tile is one link.
    expect(connections(media())).toBeGreaterThan(0);
    const canvas = page.locator('a.tile canvas').first();
    expect(await canvas.evaluate((element) => ({
      pointer: getComputedStyle(element).pointerEvents, tabIndex: (element as HTMLElement).tabIndex,
      hidden: element.closest('[aria-hidden="true"]') !== null,
    }))).toEqual({ pointer: 'none', tabIndex: -1, hidden: true });
    await expect(page.getByRole('link', { name: /^Camera 1\b/ })).toHaveCount(1);
    await policy('with four pictures');
  });

  test('main or sub by the size drawn in device pixels, again when a tile crosses the sub stream’s size, and the backing store follows', async ({ context, page, browser }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    const subs = await subSizes(fixture);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 3, 30_000);
    await tagCanvases(page);

    const check = async (where: string, want: 'main' | 'sub', target = page) => {
      await expect.poll(async () => {
        const { ratio, tiles } = await geometry(target);
        const read = (await readout(target))!;
        return tiles.map(({ name, canvas }) => {
          const size = { width: Math.round(canvas!.w * ratio), height: Math.round(canvas!.h * ratio) };
          const stats = read[name].stats;
          return {
            name, rule: expectedStream(size, subs.get(name)!), profile: stats?.profile, reason: stats?.reason,
            // The backing store is the drawn size in device pixels.
            backing: stats ? stats.canvasBytes / 4 === size.width * size.height : false,
          };
        });
      }, { message: where, timeout: 20_000 }).toEqual(names(4).map((name) => ({ name, rule: want, profile: want, reason: 'size', backing: true })));
    };
    // 1440 × 900: tiles of 719 × 427 over a 640 × 360 sub take main.
    await check('1440 × 900 at 1×', 'main');
    // 900 × 600: tiles of about 447 × 251 take sub.
    await page.setViewportSize({ width: 900, height: 600 });
    await check('900 × 600 at 1×', 'sub');
    await drawing(page, names(4), await drawn(page), 3);
    await page.setViewportSize({ width: 1440, height: 900 });
    await check('1440 × 900 again', 'main');
    expect(Object.values(await sameCanvases(page))).toEqual([true, true, true, true]);
    await policy('after changing streams');

    // The same 900 × 600 window on a 2× screen: 894 × 502 device pixels take main.
    const sharp = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 900, height: 600 }, deviceScaleFactor: 2 });
    try {
      await useLoopbackApp(sharp, fixture.origin);
      await sharp.addCookies([admin]);
      const page2 = await sharp.newPage();
      const policy2 = await watchPolicy(page2);
      await page2.goto(fixture.origin + '/');
      await drawing(page2, names(4), {}, 3, 30_000);
      await check('900 × 600 at 2×', 'main', page2);
      await policy2('at 2×');
    } finally {
      await sharp.close();
    }
  });

  test('a framed 1×2 tile is covered by the picture and shows the model’s part of it; a 2×2 in Fill is covered too', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    const user = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as Session).user_id);
    const [one, two, three, four] = fixture.cameras.map((camera) => camera.id);
    const key = `sw.grid.${installation}.${user}`;
    try {
      for (const frame of [null, [0, 0.5], [1, 0.5]] as const) {
        const layout = { v: 1, cols: 3, order: [one, two, three, four], spans: { [one]: [2, 2], [two]: [1, 2] }, frames: frame ? { [two]: frame } : {} };
        await page.evaluate(([key, value]) => localStorage.setItem(key, value), [key, JSON.stringify(layout)] as const);
        await page.reload();
        const where = `frame ${frame ? frame.join(', ') : 'centred'}`;
        await expect(page.locator(`a.tile[data-camera="${two}"]`)).toHaveAttribute('data-span', '1×2');
        await expect(page.locator(`a.tile[data-camera="${one}"]`)).toHaveAttribute('data-span', '2×2');
        await drawing(page, ['Camera 1', 'Camera 2'], {}, 5, 30_000);
        const { tiles, ratio } = await geometry(page);
        const tall = tiles.find((tile) => tile.id === two)!;
        const square = tiles.find((tile) => tile.id === one)!;
        const c = tall.picture, t = tall.tile;
        // The picture covers the tile, keeps the picture's 16:9, and the part inside the tile is the model's.
        expect(c.x, where).toBeLessThanOrEqual(t.x + 0.5);
        expect(c.y, where).toBeLessThanOrEqual(t.y + 0.5);
        expect(c.x + c.w, where).toBeGreaterThanOrEqual(t.x + t.w - 0.5);
        expect(c.y + c.h, where).toBeGreaterThanOrEqual(t.y + t.h - 0.5);
        expect(Math.abs(c.w / c.h - 16 / 9), where).toBeLessThan(0.01);
        const shown = { x: (t.x - c.x) / c.w, y: (t.y - c.y) / c.h, w: t.w / c.w, h: t.h / c.h };
        const model = cropRect(t.w, t.h, frame?.[0] ?? 0.5, frame?.[1] ?? 0.5);
        for (const side of ['x', 'y', 'w', 'h'] as const) expect(Math.abs(shown[side] - model[side]), `${where}: ${side} ${shown[side]} vs ${model[side]}`).toBeLessThan(0.002);
        expect(model.cropped).toBe(true);
        // About half the picture's width shows.
        expect(shown.w, where).toBeGreaterThan(0.4);
        expect(shown.w, where).toBeLessThan(0.6);
        // Its stream is chosen by the whole picture covering the tile; its canvas is the tile, and so is its backing store.
        const held = tall.canvas!;
        for (const side of ['x', 'y', 'w', 'h'] as const) expect(Math.abs(held[side] - t[side]), `${where}: the canvas is the tile`).toBeLessThan(0.1);
        const stats = (await readout(page))!['Camera 2'].stats!;
        expect(stats.canvasBytes / 4, where).toBe(Math.round(held.w * ratio) * Math.round(held.h * ratio));
        expect(stats.profile, where).toBe(expectedStream({ width: Math.round(c.w * ratio), height: Math.round(c.h * ratio) }, (await subSizes(fixture)).get('Camera 2')!));
        // The 2×2 is covered as well, never stretched: here as high as its picture, whose sides are cut off alike.
        const s = square.picture, q = square.tile;
        expect(Math.abs(s.w / s.h - 16 / 9), `${where}: 2×2`).toBeLessThan(0.01);
        expect([Math.abs(s.y - q.y), Math.abs(s.h - q.h), Math.abs((q.x - s.x) - (s.w - q.w) / 2)].every((off) => off < 0.5), `${where}: 2×2`).toBe(true);
        expect(s.w, `${where}: 2×2`).toBeGreaterThan(q.w + 10);
      }
    } finally {
      await page.evaluate((key) => localStorage.removeItem(key), key);
    }
    await policy('with a saved layout');
  });

  test('a camera added on the recorder gets a picture and one removed loses it, and no other tile’s canvas or picture is disturbed', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    await tagCanvases(page);
    const before = (await readout(page))!;
    // Each other tile's counter is read through the whole change: it must keep rising, never standing still for
    // as long as a second (a picture is drawn every 50 to 67 ms; the worker reports every 100 ms).
    const others = fixture.cameras.slice(0, 4).map((camera) => camera.id);
    const steady = (counted: Counted, where: string) => expectSteady(counted, others, where);
    await startCounting(page);
    const added = await fixture.addCamera('Camera 5', fixture.cameras[0].config.endpoints as { main: string; sub: string });
    try {
      await expect(page.locator('a.tile')).toHaveCount(5, { timeout: 15_000 });
      await drawing(page, ['Camera 5'], {}, 5, 30_000);
      steady(await stopCounting(page, others), 'while a camera was added and its picture started');
      await expect(page.locator(`a.tile[data-camera="${added.id}"] canvas.shown`)).toHaveCount(1);
      expect(await sameCanvases(page)).toEqual({ 'Camera 1': true, 'Camera 2': true, 'Camera 3': true, 'Camera 4': true });
      // On the same views: the same start, the same first picture, no reconnect.
      const after = (await readout(page))!;
      for (const name of names(4)) {
        expect(after[name].startedAt, name).toBe(before[name].startedAt);
        expect(after[name].stats!.firstMs, name).toBe(before[name].stats!.firstMs);
        expect(after[name].stats!.reconnectMs, name).toBeNull();
      }
      await policy('after adding a camera');
    } finally {
      await startCounting(page);
      const index = fixture.cameras.findIndex((camera) => camera.id === added.id);
      if (index >= 0) await fixture.removeCamera(index);
    }
    await expect(page.locator('a.tile')).toHaveCount(4, { timeout: 15_000 });
    // And for a second after, so the window is long enough to judge.
    await page.waitForTimeout(1_000);
    steady(await stopCounting(page, others), 'while a camera was removed');
    expect(await sameCanvases(page)).toEqual({ 'Camera 1': true, 'Camera 2': true, 'Camera 3': true, 'Camera 4': true });
    const final = (await readout(page))!;
    expect(Object.keys(final).sort()).toEqual(names(4));
    for (const name of names(4)) {
      expect(final[name].startedAt, name).toBe(before[name].startedAt);
      expect(final[name].stats!.reconnectMs, name).toBeNull();
    }
    await policy('after removing a camera');
  });

  test('a mouse drag over a tile opens its camera zoomed to that part; Esc drops the drag, and a click opens it whole', async ({ context, page }) => {
    await open(context, page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    const tile = page.locator(`a.tile[data-camera="${fixture.cameras[1].id}"]`);
    const selection = page.locator('[data-zoom-selection]');
    const zoom = () => page.evaluate(() => (window as Window & { swCameraZoom?: () => { level: number; x: number; y: number } }).swCameraZoom!());
    const box = (await tile.boundingBox())!;
    const [left, top, width, height] = (await tile.locator('.frame').getAttribute('data-picture'))!.split(' ').map(Number);
    const from = { x: Math.round(box.x + box.width * 0.5), y: Math.round(box.y + box.height * 0.3) };
    const to = { x: Math.round(box.x + box.width * 0.75), y: Math.round(box.y + box.height * 0.5) };
    const press = async () => {
      await page.mouse.move(from.x, from.y);
      await page.mouse.down();
      await page.mouse.move(to.x, to.y, { steps: 6 });
      await expect(selection).toBeVisible();
    };
    await press();
    expect(await selection.evaluate((element) => getComputedStyle(element).backgroundImage)).toContain('rgb(255, 116, 0)');
    await page.keyboard.press('Escape');
    await expect(selection).toHaveCount(0);
    await page.mouse.up();
    await expect(page).toHaveURL(fixture.origin + '/');

    await press();
    await page.mouse.up();
    await expect(page).toHaveURL(new RegExp(`/camera/${fixture.cameras[1].id}`));
    await expect.poll(async () => (await zoom()).level).toBeGreaterThan(2);
    // The middle of the part dragged over, in the whole picture, is the middle of what the camera shows.
    const z = await zoom();
    expect(z.x + 1 / z.level / 2).toBeCloseTo(((from.x + to.x) / 2 - box.x - left) / width, 2);
    expect(z.y + 1 / z.level / 2).toBeCloseTo(((from.y + to.y) / 2 - box.y - top) / height, 2);

    await page.goBack();
    await tile.click();
    await expect(page).toHaveURL(new RegExp(`/camera/${fixture.cameras[1].id}`));
    expect((await zoom()).level).toBe(1);
  });

  test('a 4:3 camera’s picture covers its tile in Fill, and is fitted inside it with black beside it with Whole picture', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    // Camera 1's main stream as probed at 4:3: only the probe's numbers in the mirror's snapshot are changed.
    const id = fixture.cameras[0].id;
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      const body = await response.json() as { items: { id: string; resource: { kind: string; data: { streams: { main: { probe?: { width?: number; height?: number } } } } } }[] };
      for (const item of body.items) {
        const probe = item.resource.kind === 'health' && item.id === id ? item.resource.data.streams.main.probe : undefined;
        if (probe) Object.assign(probe, { width: 1440, height: 1080 });
      }
      await route.fulfill({ response, json: body });
    });
    const measure = () => page.locator('a.tile').evaluateAll((tiles) => tiles.map((tile) => {
      const frame = tile.querySelector('.frame')!;
      const t = tile.getBoundingClientRect();
      const c = tile.querySelector('canvas')!.getBoundingClientRect();
      const [x, y, w, h] = (frame as HTMLElement).dataset.picture!.split(' ').map(Number);
      const style = getComputedStyle(frame);
      return {
        id: (tile as HTMLElement).dataset.camera, tile: { w: t.width, h: t.height }, canvas: { x: c.x - t.x, y: c.y - t.y, w: c.width, h: c.height }, picture: { x, y, w, h },
        image: style.backgroundImage, color: style.backgroundColor, video: getComputedStyle(tile).backgroundColor,
      };
    }));
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    // Fill, the default: four in 2 · 2 at 1440 × 900 are 719 × 427. The 4:3 picture covers the tile's width and shows
    // the middle of its height.
    const covering = (await measure()).find((frame) => frame.id === id)!;
    expect(covering.picture.w).toBeCloseTo(covering.tile.w, 1);
    expect(covering.picture.h).toBeCloseTo(covering.tile.w * 3 / 4, 1);
    expect(covering.picture.y).toBeCloseTo((covering.tile.h - covering.picture.h) / 2, 1);
    expect(covering.picture.x).toBeCloseTo(0, 1);
    // Its canvas holds the part in view alone: the tile's own box.
    expect([covering.canvas.x, covering.canvas.y, covering.canvas.w - covering.tile.w, covering.canvas.h - covering.tile.h].every((off) => Math.abs(off) < 0.1)).toBe(true);

    // Whole picture kept on this device: the same picture fitted inside the tile.
    const user = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as Session).user_id);
    const key = `sw.grid.${installation}.${user}`;
    await page.evaluate((key) => localStorage.setItem(key, '{"v":2,"pictures":"whole"}'), key);
    try {
      await page.reload();
      await drawing(page, names(4), {}, 5, 30_000);
      const frames = await measure();
      const fitted = frames.find((frame) => frame.id === id)!;
      // Fitted: the tile's full height, 4:3 wide, centred, with bars either side.
      expect(fitted.canvas.h).toBeCloseTo(fitted.tile.h, 1);
      expect(fitted.canvas.w).toBeCloseTo(fitted.tile.h * 4 / 3, 1);
      expect(fitted.canvas.x).toBeCloseTo((fitted.tile.w - fitted.canvas.w) / 2, 1);
      expect(fitted.canvas.x).toBeGreaterThan(10);
      // The bars are the frame showing beside the canvas: no sheen gradient, the video black the tile has.
      for (const frame of frames) expect({ image: frame.image, color: frame.color }, frame.id).toEqual({ image: 'none', color: frame.video });
      expect(fitted.video).toBe('rgb(0, 0, 0)');
    } finally {
      await page.evaluate((key) => localStorage.removeItem(key), key);
    }
    await policy('with a 4:3 camera');
  });

  test('a health change reaches a running tile: told its sub stream covers the tile, it changes stream on the same view', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    // The mirror's events, passed through as they are, with two of the test's own put in: Camera 1's health with a
    // sub stream as large as its main, then as it was. The page's cursor is followed so each fits the sequence.
    type Item = { id: string; version: number; resource: { kind: string; data: { streams: { sub: { probe: { width?: number | null; height?: number | null } } } } } };
    const id = fixture.cameras[0].id;
    let cursor: { generation: string; revision: number } | null = null;
    let health: Item | null = null;
    let toPage: ((message: string) => void) | null = null;
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      const body = await response.json() as { generation: string; revision: number; items: Item[] };
      cursor = { generation: body.generation, revision: body.revision };
      health = body.items.find((item) => item.id === id && item.resource.kind === 'health') ?? health;
      await route.fulfill({ response, json: body });
    });
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      const server = ws.connectToServer();
      server.onMessage((message) => {
        if (typeof message === 'string') {
          const event = JSON.parse(message) as { type: string; generation: string; revision: number; changes?: { op: string; entry?: Item }[] };
          if (event.type === 'transaction' && (!cursor || event.revision > cursor.revision)) cursor = { generation: event.generation, revision: event.revision };
          for (const change of event.changes ?? []) if (change.entry?.id === id && change.entry.resource.kind === 'health') health = change.entry;
        }
        ws.send(message);
      });
      toPage = (message) => ws.send(message);
    });
    const tell = (entry: Item) => {
      const now = cursor!;
      cursor = { generation: now.generation, revision: now.revision + 1 };
      toPage!(JSON.stringify({ type: 'transaction', generation: now.generation, previous: now.revision, revision: now.revision + 1, changes: [{ op: 'upsert', entry }] }));
    };
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    expect(toPage, 'the mirror’s events pass through the test').not.toBeNull();
    // At 1440 × 900 each tile is drawn larger than the sub stream: main.
    const before = (await readout(page))!['Camera 1'];
    expect(before.stats!.profile).toBe('main');
    await tagCanvases(page);

    const original = structuredClone(health!);
    const larger = structuredClone(original);
    Object.assign(larger.resource.data.streams.sub.probe, { width: 3840, height: 2160 });
    tell({ ...larger, version: original.version + 1 });
    await expect.poll(async () => (await readout(page))!['Camera 1'].stats!.profile, { message: 'on sub once health says it covers the tile', timeout: 15_000 }).toBe('sub');
    await drawing(page, ['Camera 1'], await drawn(page), 5);
    tell({ ...original, version: original.version + 2 });
    await expect.poll(async () => (await readout(page))!['Camera 1'].stats!.profile, { message: 'back on main once health says it does not', timeout: 15_000 }).toBe('main');
    await drawing(page, names(4), await drawn(page), 5);
    // The same canvas and the same view all along.
    const after = (await readout(page))!['Camera 1'];
    expect(after.startedAt).toBe(before.startedAt);
    expect(after.stats!.reconnectMs).toBeNull();
    expect(Object.values(await sameCanvases(page))).toEqual([true, true, true, true]);
    await policy('after two health changes');
  });

  test('a rename and a new order that moves a camera to the end leave every canvas and picture as they were', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    const ids = fixture.cameras.slice(0, 4).map((camera) => camera.id);
    const canvases = () => page.evaluate((ids) => ids.map((id) => document.querySelector(`a.tile[data-camera="${id}"] canvas`)), ids);
    await page.evaluate((ids) => {
      (window as Window & { __byId?: (Element | null)[] }).__byId = ids.map((id) => document.querySelector(`a.tile[data-camera="${id}"] canvas`));
    }, ids);
    const same = () => page.evaluate((ids) => {
      const kept = (window as Window & { __byId?: (Element | null)[] }).__byId!;
      return ids.map((id, index) => document.querySelector(`a.tile[data-camera="${id}"] canvas`) === kept[index]);
    }, ids);
    expect((await canvases()).length).toBe(4);
    const order = () => page.locator('a.tile .name').allTextContents();
    await startCounting(page);
    // The grid follows the server's camera order, which a rename leaves as it is: Camera 1 is renamed and the
    // order moves it last, so a rename and a reorder arrive together.
    const setOrder = async (camera_ids: readonly string[]) => {
      const current = await fixture.api('GET', '/camera-order');
      await fixture.api('PUT', '/camera-order', { camera_ids }, { 'If-Match': current.etag ?? '' });
    };
    try {
      await Promise.all([fixture.rename(0, 'Camera 9'), setOrder([...ids.slice(1), ids[0]])]);
      await expect.poll(order).toEqual(['Camera 2', 'Camera 3', 'Camera 4', 'Camera 9']);
      await page.waitForTimeout(1_000);
      const counted = await stopCounting(page, ids);
      expectSteady(counted, ids, 'across the rename');
      expect(await same()).toEqual([true, true, true, true]);
    } finally {
      await fixture.rename(0, 'Camera 1');
      await setOrder(ids);
    }
    await expect.poll(order).toEqual(names(4));
    expect(await same()).toEqual([true, true, true, true]);
    await policy('after a rename');
  });

  test('resizing from 1440 to 390 px wide and back keeps every canvas and its picture', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    await tagCanvases(page);
    for (const width of [390, 1440, 390, 1440]) {
      await page.setViewportSize({ width, height: 900 });
      await drawing(page, names(4), await drawn(page), 5);
      expect(await sameCanvases(page), `at ${width} px`).toEqual({ 'Camera 1': true, 'Camera 2': true, 'Camera 3': true, 'Camera 4': true });
    }
    // A grid area that briefly measures zero (through the CSSOM, which the content policy allows), then its size again.
    await page.evaluate(() => {
      const area = document.querySelector<HTMLElement>('[data-grid-area]')!;
      area.style.flex = 'none';
      area.style.height = '0px';
      area.style.paddingTop = area.style.paddingBottom = '0px';
    });
    await expect.poll(() => page.evaluate(() => document.querySelector('[data-grid-area]')!.getBoundingClientRect().height)).toBe(0);
    // Nothing of any tile shows in an area with no height (the top row only touches it): every view pauses.
    const views = async () => {
      const now = (await readout(page))!;
      return names(4).map((name) => ({ paused: now[name].paused, inView: now[name].inView }));
    };
    await expect.poll(views, { message: 'paused while the area measures zero' }).toEqual(names(4).map(() => ({ paused: true, inView: false })));
    await page.waitForTimeout(300);
    expect(await views(), 'still paused after 300 ms').toEqual(names(4).map(() => ({ paused: true, inView: false })));
    await page.evaluate(() => {
      const area = document.querySelector<HTMLElement>('[data-grid-area]')!;
      area.style.flex = area.style.height = area.style.paddingTop = area.style.paddingBottom = '';
    });
    // With its size back, every view resumes, the top row too.
    await expect.poll(views, { message: 'resumed when the area has its size again' }).toEqual(names(4).map(() => ({ paused: false, inView: true })));
    await drawing(page, names(4), await drawn(page), 5);
    expect(await sameCanvases(page), 'after the area measured zero').toEqual({ 'Camera 1': true, 'Camera 2': true, 'Camera 3': true, 'Camera 4': true });
    await policy('after resizing');
  });

  test('in a hidden tab no tile receives, decodes or draws, a page loaded hidden starts none, and every tile draws when it shows', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    const asked = watchSubscriptions(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    await tagCanvases(page);
    await setHidden(page, true);
    // A picture already on its way may land in the moment the tab hides.
    await page.waitForTimeout(300);
    const hidden0 = await work(page);
    await page.waitForTimeout(2_000);
    expect(await work(page), 'received, decoded and drawn stand still while hidden').toEqual(hidden0);
    await setHidden(page, false);
    await drawing(page, names(4), Object.fromEntries(Object.entries(hidden0).map(([name, counts]) => [name, counts.drawn])), 5);
    expect(Object.values(await sameCanvases(page))).toEqual([true, true, true, true]);
    await policy('after hiding and showing');

    // Loaded while hidden: no view starts, nothing is asked for and no media connection opens until the tab shows.
    await page.addInitScript(() => {
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    });
    const askedBefore = asked().length;
    // A socket of the page before the reload is never reported closed (its worker goes with the page): count new ones.
    let opened = 0;
    page.on('websocket', (socket) => { if (socket.url().includes('/v0/media')) opened++; });
    await page.reload();
    await expect(page.locator('a.tile')).toHaveCount(4);
    await page.waitForTimeout(2_000);
    const tiles = (await readout(page)) ?? {};
    expect({
      started: Object.values(tiles).filter((tile) => tile.started).length, asked: asked().length - askedBefore,
      opened, shown: await page.locator('a.tile canvas.shown').count(),
    }, 'loaded hidden').toEqual({ started: 0, asked: 0, opened: 0, shown: 0 });
    await setHidden(page, false);
    await drawing(page, names(4), {}, 5, 30_000);
    await policy('loaded hidden, then shown');
  });

  test('when the session ends nothing draws and no media connection is open; the same user gets the pictures back, another user sees none', async ({ context, page }) => {
    test.setTimeout(150_000);
    // A browser session of its own, so revoking it leaves the other tests' cookie alone.
    await open(context, page, await fixture.sessionCookie());
    const policy = await watchPolicy(page, { origin: fixture.origin, statuses: [401] });
    const media = watchMedia(page);
    const asked = watchSubscriptions(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    expect(connections(media())).toBeGreaterThan(0);
    // The page's subscriptions are seen here: every camera has been asked for.
    expect(new Set(asked())).toEqual(new Set(fixture.cameras.slice(0, 4).map((camera) => camera.id)));
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    const revoke = async () => {
      const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
      await fixture.api('DELETE', '/devices/' + principal);
      await expect(sheet).toBeVisible({ timeout: 10_000 });
    };

    await revoke();
    // Behind the sheet: the tiles keep their names, with no canvas, no pictures and no media connection.
    await expect(page.locator('a.tile')).toHaveCount(4);
    await expect(page.locator('canvas')).toHaveCount(0);
    expect(await readout(page)).toBeNull();
    await expect.poll(() => media()).toEqual([]);
    await page.waitForTimeout(1_000);
    await expect(page.locator('canvas')).toHaveCount(0);
    expect(media()).toEqual([]);
    await policy('with the sheet up');

    // Camera 4 is turned off behind the sheet. The same user signs in again from the sheet: the tiles are already
    // there, and health comes with the mirror's snapshot, held back here for 3 s. No view opens before it, so Camera 4
    // is never asked for. Every other picture comes back, on new canvases.
    const off = fixture.cameras[3].id;
    await fixture.updateCamera(3, { enabled: false });
    let held = 0;
    await page.route('**/v0/snapshot*', async (route) => {
      held++;
      await new Promise((done) => setTimeout(done, 3_000));
      await route.fallback();
    });
    try {
      const askedBefore = asked().length;
      await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
      await sheet.getByRole('button', { name: 'Sign in' }).click();
      await expect(sheet).toHaveCount(0);
      await page.waitForTimeout(1_500);
      expect(held, 'the snapshot is held back').toBeGreaterThan(0);
      await expect(page.locator('a.tile')).toHaveCount(4);
      expect({ canvases: await page.locator('canvas').count(), asked: asked().length - askedBefore, media: media().length },
        'while health is on its way').toEqual({ canvases: 0, asked: 0, media: 0 });
      await drawing(page, names(3), {}, 5, 30_000);
      await page.waitForTimeout(1_500);
      const again = asked().slice(askedBefore);
      expect(new Set(again), 'asked for after signing in again').toEqual(new Set(fixture.cameras.slice(0, 3).map((camera) => camera.id)));
      expect(again.filter((id) => id === off), 'Camera 4 (off) asked for').toEqual([]);
      await expect(page.locator('a.tile canvas.shown')).toHaveCount(3);
      // Only Active cameras have tiles. The four tiles above are the catalog kept behind the
      // sheet while the snapshot is held; once it is in, disabled Camera 4 has no tile and no readout entry.
      await expect(page.locator('a.tile')).toHaveCount(3);
      await expect(page.locator(`a.tile[data-camera="${off}"]`)).toHaveCount(0);
      expect(Object.keys((await readout(page))!).sort(), 'tiles with pictures').toEqual(names(3));
      await expect.poll(() => media().length).toBeGreaterThan(0);
      connections(media());
      await policy('signed in again');
    } finally {
      await page.unroute('**/v0/snapshot*');
      await fixture.updateCamera(3, { enabled: true });
    }

    // Someone with no cameras shared signs in from the sheet: no canvas at any point, so no last picture either.
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'No cameras', grants: [] });
    await revoke();
    await expect(page.locator('canvas')).toHaveCount(0);
    await page.evaluate(() => {
      const w = window as Window & { __canvasesAdded?: number };
      w.__canvasesAdded = 0;
      new MutationObserver((records) => {
        for (const record of records) for (const node of record.addedNodes) {
          if (node instanceof Element && (node.matches('canvas') || node.querySelector('canvas'))) w.__canvasesAdded!++;
        }
      }).observe(document, { subtree: true, childList: true });
    });
    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation(viewer));
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
    await expect(page.getByText('No cameras are shared with you yet.', { exact: true })).toBeVisible({ timeout: 10_000 });
    await page.waitForTimeout(1_500);
    expect(await page.evaluate(() => (window as Window & { __canvasesAdded?: number }).__canvasesAdded)).toBe(0);
    await expect(page.locator('canvas')).toHaveCount(0);
    expect(media()).toEqual([]);
    await policy('signed in as someone else');
  });

  test('leaving the grid for Settings stops every picture, and coming back brings them back on the same media connections', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watchPolicy(page, { origin: fixture.origin, statuses: [], closedMedia: browserName });
    const media = watchMedia(page);
    let opened = 0;
    const lanes = new Map<string, number>();
    // Three, as a grid of large cameras has: these four send too little for that by themselves.
    await page.addInitScript(() => localStorage.setItem('sw.live.connections', '3'));
    page.on('websocket', (socket) => {
      if (!socket.url().includes('/v0/media')) return;
      opened++;
      socket.on('framesent', ({ payload }) => {
        const message = typeof payload === 'string' ? JSON.parse(payload) as { type?: string; lanes?: unknown[] } : {};
        if (message.type === 'subscribe') lanes.set(socket.url(), message.lanes!.length);
      });
    });
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    // Every tile starts on the first; the others open a few seconds later, and each tile goes over to its own.
    const places = async () => Object.fromEntries(Object.entries((await readout(page))!).map(([name, { stats }]) => [name, stats!.connection]));
    await expect.poll(async () => Object.values(await places()).sort(), { timeout: 20_000 }).toEqual([1, 1, 2, 3]);
    expect(connections(media())).toBe(3);
    await policy('on the grid');
    policy.away(true);
    await page.getByRole('link', { name: 'Settings' }).click();
    await expect(page).toHaveURL(fixture.origin + '/settings');
    await expect(page.locator('canvas')).toHaveCount(0);
    expect(await readout(page)).toBeNull();
    // The connections are kept for 20 s, with no camera on them.
    await expect.poll(() => [...lanes.values()]).toEqual([0, 0, 0]);
    expect(connections(media())).toBe(3);
    await policy('on Settings');
    await page.getByRole('link', { name: 'Cameras', exact: true }).click();
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('a.tile canvas:not(.saved, .text)')).toHaveCount(4);
    policy.away(false);
    await drawing(page, names(4), {}, 5, 30_000);
    expect({ open: media().length, opened }).toEqual({ open: 3, opened: 3 });
    expect(Object.values(await places()).sort()).toEqual([1, 1, 2, 3]);
    await expect(page.locator('a.tile canvas.saved')).toHaveCount(0);
    await policy('back on the grid');
  });
});

test.describe('pictures in sixteen tiles', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(16);
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, width: number, height: number) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width, height });
  }

  /** Saves the design's one-column phone layout for this browser and reloads: a tile the height of the grid area. */
  async function oneColumn(page: Page) {
    const user = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as Session).user_id);
    const installation = (await fixture.api<Info>('GET', '/info')).value.id;
    const layout = { v: 1, cols: 1, order: fixture.cameras.map((camera) => camera.id), spans: {}, frames: {} };
    await page.evaluate(([key, value]) => localStorage.setItem(key, value), [`sw.grid.${installation}.${user}`, JSON.stringify(layout)] as const);
    await page.reload();
    await expect(page.locator('a.tile')).toHaveCount(16);
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-kind', 'layout');
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-mode', 'scroll');
  }

  /** Which tiles show any part of themselves inside the grid area, by geometry alone. */
  async function inView(page: Page) {
    const { area, tiles } = await geometry(page);
    const visible = (t: { x: number; y: number; w: number; h: number }) =>
      Math.min(t.x + t.w, area.x + area.w) - Math.max(t.x, area.x) > 0.5 && Math.min(t.y + t.h, area.y + area.h) - Math.max(t.y, area.y) > 0.5;
    return { shown: tiles.filter((tile) => visible(tile.tile)).map((tile) => tile.name), hidden: tiles.filter((tile) => !visible(tile.tile)).map((tile) => tile.name) };
  }

  test('at 844 × 390 the tiles out of view decode nothing; scrolling brings them to life and stops the ones that left', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page, 844, 390);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(16);
    await expect(page.locator('[data-grid]')).toHaveAttribute('data-mode', 'scroll');
    // Fit all here is four rows of four at 209 × 118, three of them in view: the last row at the top, and the first
    // at the bottom, are out of view.
    const fit = await inView(page);
    expect(fit.hidden).toEqual(names(16).slice(12));
    await drawing(page, fit.shown, {}, 5, 40_000);
    await page.locator('[data-grid-area]').evaluate((area) => { area.scrollTop = area.scrollHeight; });
    const end = await inView(page);
    expect(end.hidden).toEqual(names(4));
    await drawing(page, end.shown, await drawn(page), 5, 40_000);
    await expect.poll(async () => Object.entries((await readout(page))!).filter(([, tile]) => tile.paused || !tile.inView).map(([name]) => name)).toEqual(names(4));

    // The design's phone layout, one column, scrolls a tile the height of the grid area at a time: most are out of view.
    await oneColumn(page);
    const top = await inView(page);
    expect(top.hidden.length, 'some tiles are out of view at the top').toBeGreaterThan(0);
    expect(top.shown.length, 'some tiles are in view at the top').toBeGreaterThan(0);
    await drawing(page, top.shown, {}, 5, 40_000);

    /** In view: started, not paused, drawing. Out of view: never started or paused, and its counter stands still. */
    const check = async (where: string, shown: string[], hidden: string[]) => {
      await expect.poll(async () => {
        const read = (await readout(page))!;
        return {
          shown: shown.filter((name) => !(read[name].inView && read[name].started && !read[name].paused)),
          hidden: hidden.filter((name) => read[name].inView || (read[name].started && !read[name].paused)),
        };
      }, { message: where, timeout: 10_000 }).toEqual({ shown: [], hidden: [] });
      // A picture already on its way when a view paused may still arrive just after the readout says paused: the
      // tiles out of view are compared from the moment their counters have stood still for a second. A 300 ms window
      // was too short for a 4K picture in flight: a tile filling the width in Fill draws the main stream here, and in
      // WebKit its last picture could land after the window had closed.
      let before = await work(page);
      let since = Date.now();
      await expect.poll(async () => {
        const now = await work(page);
        if (hidden.some((name) => JSON.stringify(now[name]) !== JSON.stringify(before[name]))) {
          before = now;
          since = Date.now();
        }
        return Date.now() - since >= 1_000;
      }, { message: `${where}: the tiles out of view settle`, intervals: [250], timeout: 8_000 }).toBe(true);
      await page.waitForTimeout(1_500);
      const after = await work(page);
      for (const name of hidden) expect(after[name], `${where}: ${name} out of view receives, decodes and draws nothing`).toEqual(before[name]);
      for (const name of shown) expect(after[name].drawn - before[name].drawn, `${where}: ${name} in view`).toBeGreaterThan(5);
    };
    await check('at the top', top.shown, top.hidden);
    for (const name of top.hidden) expect((await readout(page))![name].started, `${name} never started`).toBe(false);
    await tagCanvases(page);
    const startedAt = Object.fromEntries(Object.entries((await readout(page))!).map(([name, tile]) => [name, tile.startedAt]));

    await page.locator('[data-grid-area]').evaluate((area) => { area.scrollTop = area.scrollHeight; });
    const bottom = await inView(page);
    expect(bottom.shown.some((name) => top.hidden.includes(name)), 'scrolling brought new tiles into view').toBe(true);
    expect(bottom.hidden.some((name) => top.shown.includes(name)), 'scrolling took tiles out of view').toBe(true);
    await drawing(page, bottom.shown.filter((name) => top.hidden.includes(name)), {}, 5, 30_000);
    await check('at the bottom', bottom.shown, bottom.hidden);

    await page.locator('[data-grid-area]').evaluate((area) => { area.scrollTop = 0; });
    await check('back at the top', top.shown, top.hidden);
    // Only the tiles in view count as views drawing: with one in view and the others paused, it draws on the single
    // view's delay (none), not the grid's.
    expect(top.shown, 'one tile in view at the top').toHaveLength(1);
    await expect.poll(async () => (await readout(page))![top.shown[0]].stats!.playoutDelayUs, { message: 'one tile in view: no grid delay' }).toBe(0);
    // The tiles that came back resumed on the same canvas and the same view.
    const same = await sameCanvases(page);
    const now = (await readout(page))!;
    for (const name of top.shown) {
      expect(same[name], `${name}: the same canvas`).toBe(true);
      expect(now[name].startedAt, `${name}: the same view`).toBe(startedAt[name]);
    }
    await policy('after scrolling');
  });

  test('a tile flush against the grid area’s bottom edge starts as soon as two pixels of it scroll into view', async ({ context, page }) => {
    await open(context, page, 844, 390);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await oneColumn(page);
    // Scrolled so that the third tile's top edge lies exactly on the bottom edge of the area's scrolling box (its
    // padding box, which an IntersectionObserver rooted on it uses): it touches the area, with no overlap.
    const edge = () => page.evaluate(() => {
      const area = document.querySelector<HTMLElement>('[data-grid-area]')!;
      const tile = document.querySelectorAll<HTMLElement>('a.tile')[2];
      const bottom = area.getBoundingClientRect().top + area.clientTop + area.clientHeight;
      return { name: tile.querySelector('.name')!.textContent!, top: tile.getBoundingClientRect().top, bottom, scrollTop: area.scrollTop };
    });
    await page.locator('[data-grid-area]').evaluate((area) => {
      const tile = document.querySelectorAll<HTMLElement>('a.tile')[2];
      const top = tile.getBoundingClientRect().top - area.getBoundingClientRect().top - area.clientTop + area.scrollTop;
      area.scrollTop = top - area.clientHeight;
    });
    const flush = await edge();
    expect(flush.scrollTop, 'the area scrolled').toBeGreaterThan(0);
    expect(flush.top, `${flush.name}'s top edge on the area's bottom edge`).toBe(flush.bottom);
    await page.waitForTimeout(300);
    expect((await readout(page))![flush.name], 'touching is not in view').toMatchObject({ started: false, inView: false });

    await page.locator('[data-grid-area]').evaluate((area) => { area.scrollTop += 2; });
    expect((await edge()).top).toBe(flush.bottom - 2);
    await drawing(page, [flush.name], {}, 5, 20_000);
    expect((await readout(page))![flush.name]).toMatchObject({ started: true, paused: false, inView: true });
    await policy('after scrolling a tile flush with the edge into view');
  });

  test('a camera whose grant is removed and given back gets a new tile that waits, with its sheen, for its own first picture', async ({ context, page }) => {
    const viewer = randomUUID();
    const grants = (count: number[]) => count.map((index) => ({ camera_id: fixture.cameras[index].id, live: true, playback: true }));
    await fixture.user(viewer, { role: 'viewer', name: 'Grant viewer', grants: grants([0, 1, 2, 3]) });
    // In this group, which redeems one code before it: the server takes five a minute from one address.
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie(viewer)]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4), {}, 5, 30_000);
    const id = fixture.cameras[1].id;
    // From now on, what the tile for that camera is like when it is added and up to its canvas first showing.
    await page.evaluate((id) => {
      type Seen = { added: number; shownWhenAdded: boolean | null; waitingSeen: boolean; shown: boolean; waitingWhenShown: boolean | null };
      const seen: Seen = { added: 0, shownWhenAdded: null, waitingSeen: false, shown: false, waitingWhenShown: null };
      (window as Window & { __returned?: Seen }).__returned = seen;
      const visit = (tile: Element) => {
        const shown = tile.querySelector('canvas')?.classList.contains('shown') ?? false;
        const waiting = tile.classList.contains('waiting');
        if (seen.shown) return;
        if (waiting) seen.waitingSeen = true;
        if (shown) { seen.shown = true; seen.waitingWhenShown = waiting; }
      };
      new MutationObserver((records) => {
        for (const record of records) {
          for (const node of record.addedNodes) {
            if (!(node instanceof Element)) continue;
            for (const tile of [node, ...node.querySelectorAll('a.tile')].filter((element) => element.matches(`a.tile[data-camera="${id}"]`))) {
              seen.added++;
              seen.shownWhenAdded = tile.querySelector('canvas')?.classList.contains('shown') ?? false;
              visit(tile);
            }
          }
          const tile = record.target instanceof Element ? record.target.closest(`a.tile[data-camera="${id}"]`) : null;
          if (tile && seen.added) visit(tile);
        }
      }).observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ['class'] });
    }, id);

    const etag = async () => (await fixture.api('GET', '/users/' + viewer)).etag;
    await fixture.user(viewer, { role: 'viewer', name: 'Grant viewer', grants: grants([0, 2, 3]) }, await etag());
    await expect(page.locator('a.tile')).toHaveCount(3, { timeout: 15_000 });
    expect(Object.keys((await readout(page))!).sort()).toEqual(['Camera 1', 'Camera 3', 'Camera 4']);
    await fixture.user(viewer, { role: 'viewer', name: 'Grant viewer', grants: grants([0, 1, 2, 3]) }, await etag());
    await expect(page.locator('a.tile')).toHaveCount(4, { timeout: 15_000 });
    await drawing(page, ['Camera 2'], {}, 5, 30_000);
    await expect(page.locator(`a.tile[data-camera="${id}"] canvas.shown`)).toHaveCount(1);
    expect(await page.evaluate(() => (window as Window & { __returned?: unknown }).__returned)).toEqual({
      added: 1, shownWhenAdded: false, waitingSeen: true, shown: true, waitingWhenShown: false,
    });
    await policy('after a grant was removed and given back');
  });

  test('sixteen tiles over ten seconds: every tile draws, through at most three media connections, with nothing on the page changing per picture', async ({ context, page }, testInfo) => {
    test.setTimeout(150_000);
    await open(context, page, 1440, 900);
    const policy = await watchPolicy(page);
    const media = watchMedia(page);
    await page.goto(fixture.origin + '/');
    const all = names(16);
    await expect(page.locator('a.tile')).toHaveCount(16);
    await drawing(page, all, {}, 10, 60_000);
    await expect(page.locator('a.tile canvas.shown')).toHaveCount(16);
    // Every change to the grid's elements while the pictures run.
    await page.evaluate(() => {
      const w = window as Window & { __changes?: string[] };
      w.__changes = [];
      new MutationObserver((records) => {
        for (const record of records) w.__changes!.push(`${record.type} ${(record.target as Element).nodeName ?? ''} ${record.attributeName ?? ''}`);
      }).observe(document.querySelector('[data-grid]')!, { subtree: true, childList: true, attributes: true, characterData: true });
    });
    type Snapshot = { cameras: Record<string, Tile>; pageWorkMs: number };
    const snapshot = () => page.evaluate(() => (window as Window & { swGridPictures?: () => Snapshot }).swGridPictures!());
    const s0 = await snapshot();
    const t0 = Date.now();
    await page.waitForTimeout(10_000);
    const s1 = await snapshot();
    const seconds = (Date.now() - t0) / 1000;
    const changes = await page.evaluate(() => (window as Window & { __changes?: string[] }).__changes!);
    const nameOf = Object.fromEntries((await geometry(page)).tiles.map((tile) => [tile.id, tile.name]));
    const counters = Object.keys(s1.cameras).map((id) => {
      const a = s0.cameras[id].stats!, b = s1.cameras[id].stats!;
      return {
        tile: nameOf[id], profile: b.profile, codec: b.codec, drawn: b.drawn - a.drawn, late: b.late - a.late,
        dropped: b.dropped - a.dropped, decoded: b.decoded - a.decoded, received: b.received - a.received,
      };
    }).sort((a, b) => all.indexOf(a.tile) - all.indexOf(b.tile));
    const report = { browser: testInfo.project.name, seconds: Math.round(seconds * 10) / 10, pageWorkMs: Math.round((s1.pageWorkMs - s0.pageWorkMs) * 10) / 10, domChanges: changes.length, counters };
    console.log(JSON.stringify(report));
    await testInfo.attach('sixteen-tile-counters', { body: JSON.stringify(report, null, 2), contentType: 'application/json' });
    // Every tile drew all through the ten seconds; a sub stream runs at 15 pictures a second.
    for (const row of counters) expect(row.drawn, row.tile).toBeGreaterThan(50);
    // The page's time passing messages to and from the worker over the ten seconds: measured at 0.5 ms in Chrome and
    // 0 in WebKit (its clock is coarser than one message). 50 ms is a hundred times that, and 0.5 % of the window.
    expect(report.pageWorkMs, 'page message time over ten seconds, ms').toBeLessThan(50);
    expect(connections(media())).toBeGreaterThan(0);
    // Nothing on the grid changed while the pictures ran: no state, layout or style per picture.
    expect(changes).toEqual([]);
    await policy('with sixteen pictures');
  });
});
