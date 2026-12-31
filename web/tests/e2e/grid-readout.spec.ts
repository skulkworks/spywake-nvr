import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import { fitAll } from '../../src/ui/grid';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The grid's performance readout (I, or its button), against a server fixture with simulated cameras. Every context
// goes through useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so
// nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or attaches a picture of a tile: every assertion
// is on numbers and boxes read in the page.

type Hook = { on: boolean; timers: number; ticks: number };
type TileFigures = {
  id: string; name: string;
  fps?: string; mbps?: string; late?: string; dropped?: string; size?: string; codec?: string; profile?: string; reason?: string;
  lines: string[];
};
type Figures = { tiles: Record<string, TileFigures | null>; totals: { playing?: string; fps?: string; mbps?: string; page?: string; text: string } | null };

/** The readout's own test hook: whether it is on, its timers running on the page, and the readings it has taken. */
const hook = (page: Page) => page.evaluate(() => (window as Window & { swGridReadout?: () => Hook }).swGridReadout?.() ?? null);

/** What each tile's panel and the grid's line show, by camera name: the data attributes and the lines as rendered. */
function figures(page: Page): Promise<Figures> {
  return page.evaluate(() => {
    const tiles: Record<string, TileFigures | null> = {};
    for (const tile of document.querySelectorAll<HTMLElement>('a.tile')) {
      const name = tile.querySelector('.name')!.textContent!;
      const panel = tile.querySelector<HTMLElement>('.readout');
      tiles[name] = panel ? {
        id: tile.dataset.camera!, name, fps: panel.dataset.readoutFps, mbps: panel.dataset.readoutMbps, late: panel.dataset.readoutLate,
        dropped: panel.dataset.readoutDropped, size: panel.dataset.readoutSize, codec: panel.dataset.readoutCodec,
        profile: panel.dataset.readoutProfile, reason: panel.dataset.readoutReason,
        lines: [...panel.querySelectorAll<HTMLElement>('.readout-line')].filter((line) => line.offsetParent !== null).map((line) => line.innerText),
      } : null;
    }
    const line = document.querySelector<HTMLElement>('[data-readout-totals]');
    return {
      tiles,
      totals: line ? { playing: line.dataset.readoutPlaying, fps: line.dataset.readoutFps, mbps: line.dataset.readoutMbps, page: line.dataset.readoutPage, text: line.innerText } : null,
    };
  });
}

/** Each camera's pictures a second as the server probed them, by camera name and stream. */
async function probedRates(fixture: RecorderFixture) {
  type Probe = { fps?: number | null };
  const status = await fixture.api<{ cameras: { id: string; value: { streams: { main: { probe: Probe }; sub: { probe: Probe } } } }[] }>('GET', '/status');
  return new Map(fixture.cameras.map((camera) => {
    const streams = status.value.cameras.find((item) => item.id === camera.id)?.value.streams;
    return [camera.name, { main: streams?.main.probe.fps ?? 0, sub: streams?.sub.probe.fps ?? 0 }];
  }));
}

/** Sets document.hidden and visibilityState as a hidden or shown tab has them, and says so to the page's listeners. */
async function setHidden(page: Page, hidden: boolean) {
  await page.evaluate((hidden) => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => hidden ? 'hidden' : 'visible' });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
}

/**
 * Collects content-policy violations, page errors and console errors; only the failed API requests a test expects pass.
 * Turns the page's diagnostics switch on before it loads, so the grid registers its test hooks (`swGridReadout`).
 */
async function watchPolicy(page: Page, expected: { origin: string; statuses: readonly number[] } = { origin: '', statuses: [] }) {
  await page.addInitScript(() => { (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true; });
  const errors: string[] = [];
  page.on('console', (message) => {
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(message.text());
    const allowed = failed !== null && expected.statuses.includes(Number(failed[1])) && message.location().url.startsWith(expected.origin + '/v0/');
    if (message.type() === 'error' && !allowed) errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      styleAttributes: [...document.querySelectorAll('[style]')].filter((element) => element.closest('.readout, .grid-totals')).length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, styleAttributes: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
}

type Tile = { stats: LiveStats | null };
/** Pictures drawn so far by every tile, by camera name. */
function drawn(page: Page): Promise<Record<string, number>> {
  return page.evaluate(() => {
    const read = (window as Window & { swGridPictures?: () => { cameras: Record<string, Tile> } }).swGridPictures;
    const result: Record<string, number> = {};
    for (const [id, tile] of Object.entries(read?.().cameras ?? {})) {
      result[document.querySelector(`a.tile[data-camera="${id}"] .name`)?.textContent ?? id] = tile.stats?.drawn ?? 0;
    }
    return result;
  });
}

async function drawing(page: Page, tiles: readonly string[], count = 5, timeout = 30_000) {
  await expect.poll(async () => {
    const now = await drawn(page);
    return tiles.filter((name) => (now[name] ?? 0) < count);
  }, { timeout, message: `tiles not drawing: ${tiles.join(', ')}` }).toEqual([]);
}

const names = (count: number) => Array.from({ length: count }, (_, index) => `Camera ${index + 1}`);
const toggle = (page: Page) => page.getByRole('button', { name: 'Performance figures' });

/**
 * Waits until every named tile shows a known pictures-a-second figure, and returns the figures. The default allows for
 * a camera reconnecting or a loaded machine; only the test of how soon the first figures come passes 3 s.
 */
async function figuresKnown(page: Page, tiles: readonly string[], timeout = 15_000) {
  let last: Figures | undefined;
  await expect.poll(async () => {
    last = await figures(page);
    return tiles.filter((name) => last!.tiles[name]?.fps === undefined);
  }, { timeout, message: 'tiles without figures' }).toEqual([]);
  return last!;
}

/** The grid area's content box, which the page lays the tiles out in, and every tile's width. */
function gridArea(page: Page) {
  return page.evaluate(() => {
    const area = document.querySelector<HTMLElement>('[data-grid-area]');
    if (!area) return { W: 0, H: 0, upright: false, widths: [] };
    const style = getComputedStyle(area);
    return {
      W: area.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight),
      H: area.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom),
      // A phone held upright has a Fill of its own.
      upright: innerWidth < 600 && innerHeight >= innerWidth,
      widths: [...area.querySelectorAll<HTMLElement>('a.tile')].map((tile) => tile.getBoundingClientRect().width),
    };
  });
}

/** Waits, after a resize, until the tiles are as wide as the layout model places them in the grid area the page has now. */
async function placed(page: Page, model: (W: number, H: number, phoneUpright: boolean) => readonly { w: number }[]) {
  await expect.poll(async () => {
    const area = await gridArea(page);
    const want = model(area.W, area.H, area.upright).map((tile) => tile.w).sort((a, b) => a - b);
    const have = [...area.widths].sort((a, b) => a - b);
    return have.length === want.length && have.every((width, index) => Math.abs(width - want[index]) <= 0.5);
  }, { timeout: 10_000, message: 'tiles not placed as the layout model has them' }).toBe(true);
}
// Fill, this device's default picture setting.
const fitAllOf = (count: number) => (W: number, H: number, phoneUpright: boolean) => fitAll(count, W, H, { pictures: 'fill', phoneUpright }).tiles;

test.describe('the readout on four tiles', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // With the fake detector, which reports nothing until a test scripts it, so a test can light a tile's class chip.
    fixture = await RecorderFixture.start(4, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterEach(async () => {
    await fixture?.scriptAnalysis([]);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, cookie = admin, width = 1440, height = 900) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize({ width, height });
  }

  test('off by default with nothing of it running; I shows each tile’s figures within three seconds, near its camera’s rate, and totals that add up', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4));
    expect(await hook(page)).toEqual({ on: false, timers: 0, ticks: 0 });
    await expect(page.locator('a.tile .readout')).toHaveCount(0);
    await expect(page.locator('[data-readout-totals]')).toHaveCount(0);
    await expect(toggle(page)).toHaveAttribute('aria-pressed', 'false');
    await page.waitForTimeout(1_500);
    expect(await hook(page), 'still nothing after a second and a half').toEqual({ on: false, timers: 0, ticks: 0 });

    await page.keyboard.press('i');
    const turnedOn = Date.now();
    await expect(toggle(page)).toHaveAttribute('aria-pressed', 'true');
    const shown = await figuresKnown(page, names(4), 3_000);
    expect(Date.now() - turnedOn, 'figures within three seconds').toBeLessThan(3_000);
    for (const name of names(4)) expect(shown.tiles[name]!.fps, `${name}: a first figure`).toMatch(/^\d+(\.\d+)?$/);
    expect(await hook(page)).toMatchObject({ on: true, timers: 1 });
    // Once the window has two seconds of readings, against the rate the server probed for the stream each tile shows.
    const rates = await probedRates(fixture);
    const near = (figuresNow: Figures, when: string) => {
      for (const name of names(4)) {
        const tile = figuresNow.tiles[name]!;
        const expected = rates.get(name)![tile.profile as 'main' | 'sub'];
        expect(expected, `${name}: probed rate`).toBeGreaterThan(0);
        expect(Math.abs(Number(tile.fps) - expected), `${name} ${when}: ${tile.fps} pictures a second against ${expected}`).toBeLessThanOrEqual(2);
        expect(Number(tile.mbps), `${name} ${when}: megabits a second`).toBeGreaterThan(0);
      }
    };
    await page.waitForTimeout(2_000);
    const now = await figures(page);
    near(now, 'two seconds on');
    for (const name of names(4)) {
      const tile = now.tiles[name]!;
      expect(tile.lines, `${name}: two lines on a wide tile`).toHaveLength(2);
      expect(tile.lines[0]).toMatch(/^(4K|HD|SD) · (Main|Sub) · H\.26[45] · \d+ fps$/);
      expect(tile.lines[1]).toMatch(/^(\d+(\.\d)?|<0\.1) Mbit\/s · (\d+%|<1%) late · \d+ dropped$/);
    }
    // The totals add up to the tiles' figures.
    const tiles = Object.values(now.tiles).filter((tile) => tile !== null);
    expect(Number(now.totals!.playing)).toBe(4);
    const sum = (key: 'fps' | 'mbps') => tiles.reduce((total, tile) => total + Number(tile![key]), 0);
    expect(Math.abs(Number(now.totals!.fps) - sum('fps')), 'total pictures a second').toBeLessThan(0.05);
    expect(Math.abs(Number(now.totals!.mbps) - sum('mbps')), 'total megabits a second').toBeLessThan(0.05);
    expect(now.totals!.text).toMatch(/^4 playing · \d+ fps · \d+(\.\d)? Mbit\/s$/);

    // I again: everything of it goes, timer and all.
    await page.keyboard.press('i');
    await expect(page.locator('a.tile .readout')).toHaveCount(0);
    await expect(page.locator('[data-readout-totals]')).toHaveCount(0);
    expect(await hook(page)).toMatchObject({ on: false, timers: 0 });
    // A modifier, or typing into a field, is not the key. The field is put in through the DOM, as a dialog's would be.
    await page.keyboard.press('Shift+I');
    await page.keyboard.press('Control+i');
    await page.evaluate(() => {
      const field = document.createElement('input');
      field.id = 'readout-probe-field';
      field.setAttribute('aria-label', 'Probe field');
      document.body.append(field);
    });
    const field = page.locator('#readout-probe-field');
    await field.focus();
    await page.keyboard.type('ii');
    await expect(field).toHaveValue('ii');
    await field.evaluate((element) => element.remove());
    await page.waitForTimeout(300);
    expect(await hook(page)).toMatchObject({ on: false, timers: 0 });
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('0');
    // I held down: the five keydowns after the first repeat, and only the first counts (six toggles would end off).
    await page.keyboard.down('i');
    for (let i = 0; i < 5; i++) await page.keyboard.down('i');
    await page.keyboard.up('i');
    expect(await hook(page), 'held I').toMatchObject({ on: true, timers: 1 });
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('1');
    await page.keyboard.press('i');
    expect(await hook(page)).toMatchObject({ on: false, timers: 0 });
    await policy('after turning it on and off');
  });

  test('a tile that stops playing shows no figures, and the totals count only the tiles playing; a disabled camera has no tile and no figures', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4));
    await toggle(page).click();
    await figuresKnown(page, names(4));
    // Watch Camera 4's tile: the first time its state leaves live, whether its panel is still there in that update.
    await page.evaluate(() => {
      const tile = [...document.querySelectorAll<HTMLElement>('a.tile')].find((element) => element.querySelector('.name')?.textContent === 'Camera 4')!;
      const w = window as Window & { __leftLive?: { tone: string; panel: boolean } };
      new MutationObserver(() => {
        if (w.__leftLive || tile.dataset.tone === 'live') return;
        w.__leftLive = { tone: tile.dataset.tone ?? '', panel: tile.querySelector('.readout') !== null };
      }).observe(tile, { attributes: true, attributeFilter: ['data-tone'] });
    });
    // Camera 4 stays Active but its address goes to a loopback endpoint that never answers, so it stops playing and
    // its tile stays (a Disabled camera has no tile at all, checked after).
    const real = fixture.cameras[3].config.endpoints as { main: string; sub: string };
    try {
      await fixture.updateCamera(3, { endpoints: await fixture.silentEndpoint() });
      const leftLive = () => page.evaluate(() => (window as Window & { __leftLive?: { tone: string; panel: boolean } }).__leftLive ?? null);
      await expect.poll(leftLive, { timeout: 15_000 }).not.toBeNull();
      expect(await leftLive(), 'the panel goes in the same update as the state leaves live').toMatchObject({ panel: false });
      expect((await figures(page)).tiles['Camera 4']).toBeNull();
      await expect(page.locator('a.tile[data-camera] .readout')).toHaveCount(3);
      await expect.poll(async () => (await figures(page)).totals?.playing).toBe('3');
      await page.waitForTimeout(1_500);
      expect((await figures(page)).tiles['Camera 4'], 'still none').toBeNull();

      // Disabled, Camera 4 leaves the grid: no tile, no figures, and the totals still count three.
      await fixture.updateCamera(3, { enabled: false });
      await expect(page.locator('a.tile')).toHaveCount(3);
      expect(Object.keys((await figures(page)).tiles).sort()).toEqual(names(3));
      await expect.poll(async () => (await figures(page)).totals?.playing).toBe('3');
    } finally {
      await fixture.updateCamera(3, { enabled: true, endpoints: real });
    }
    await expect(page.locator('a.tile')).toHaveCount(4);
    await policy('with a camera stopped, then disabled');
  });

  test('the choice is kept for this device: it survives a reload, and so does turning it off', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4));
    await page.keyboard.press('i');
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('1');
    await page.reload();
    await expect.poll(() => hook(page)).toMatchObject({ on: true, timers: 1 });
    await expect(toggle(page)).toHaveAttribute('aria-pressed', 'true');
    await figuresKnown(page, names(4));
    await page.keyboard.press('i');
    await page.reload();
    await expect(page.locator('a.tile')).toHaveCount(4);
    await drawing(page, names(4));
    expect(await hook(page)).toEqual({ on: false, timers: 0, ticks: 0 });
    await expect(page.locator('a.tile .readout')).toHaveCount(0);
    await policy('after reloading');
  });

  test('it stops reading in a hidden tab and under the signed-out sheet, and resumes', async ({ context, page }) => {
    test.setTimeout(150_000);
    // A browser session of its own, so revoking it leaves the other tests' cookie alone.
    await open(context, page, await fixture.sessionCookie());
    const policy = await watchPolicy(page, { origin: fixture.origin, statuses: [401] });
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4));
    await page.keyboard.press('i');
    await figuresKnown(page, names(4));

    await setHidden(page, true);
    const hidden = await hook(page);
    expect(hidden).toMatchObject({ on: true, timers: 0 });
    await page.waitForTimeout(2_500);
    expect(await hook(page), 'no reading while hidden').toEqual(hidden);
    await setHidden(page, false);
    await expect.poll(() => hook(page)).toMatchObject({ timers: 1 });
    await expect.poll(async () => (await hook(page))!.ticks, { timeout: 5_000 }).toBeGreaterThan(hidden!.ticks + 1);
    await figuresKnown(page, names(4));

    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    await expect(sheet).toBeVisible({ timeout: 10_000 });
    await expect(page.locator('a.tile .readout')).toHaveCount(0);
    const behind = await hook(page);
    expect(behind).toMatchObject({ on: true, timers: 0 });
    await page.waitForTimeout(2_500);
    expect(await hook(page), 'no reading behind the sheet').toEqual(behind);
    await expect(page.locator('a.tile .readout')).toHaveCount(0);

    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
    await drawing(page, names(4));
    await expect.poll(() => hook(page)).toMatchObject({ on: true, timers: 1 });
    await figuresKnown(page, names(4));
    expect((await hook(page))!.ticks).toBeGreaterThan(behind!.ticks);
    await policy('after the sheet');
  });

  test('narrow tiles keep the shortened forms: the first line below 220 px, the pictures a second below 180 px', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4));
    await page.keyboard.press('i');
    const bands = new Set<string>();
    // In Fill tiles take the full width or a share of it: 700 × 200 is one row of four at 173 px, under 180.
    for (const [width, height] of [[1440, 900], [390, 844], [420, 560], [340, 640], [700, 200]]) {
      await page.setViewportSize({ width, height });
      await placed(page, fitAllOf(4));
      await figuresKnown(page, names(4));
      const rows = await page.evaluate(() => [...document.querySelectorAll<HTMLElement>('a.tile')].map((tile) => {
        const panel = tile.querySelector<HTMLElement>('.readout');
        const lines = panel ? [...panel.querySelectorAll<HTMLElement>('.readout-line')].filter((line) => line.offsetParent !== null).map((line) => line.innerText) : [];
        return { width: tile.getBoundingClientRect().width, lines };
      }));
      for (const { width: tileWidth, lines } of rows) {
        const where = `a ${Math.round(tileWidth)} px tile at ${width} × ${height}`;
        if (tileWidth >= 220) {
          bands.add('two lines');
          expect(lines, where).toHaveLength(2);
        } else if (tileWidth >= 180) {
          bands.add('first line');
          expect(lines, where).toHaveLength(1);
          expect(lines[0], where).toMatch(/^(4K|HD|SD) · (Main|Sub) · H\.26[45] · (\d+|–) fps$/);
        } else {
          bands.add('fps only');
          expect(lines, where).toHaveLength(1);
          expect(lines[0], where).toMatch(/^(\d+|–) fps$/);
        }
      }
    }
    expect([...bands].sort()).toEqual(['first line', 'fps only', 'two lines']);
    await policy('at three widths');
  });

  test('no text of the readout overlaps the tile labels or marks, at 1440 × 900 and 390 × 844', async ({ context, page }) => {
    await open(context, page);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(4));
    await page.keyboard.press('i');
    for (const [width, height] of [[1440, 900], [390, 844]]) {
      await page.setViewportSize({ width, height });
      await placed(page, fitAllOf(4));
      await figuresKnown(page, names(4));
      await expect(page.locator('[data-readout-totals]')).toHaveCount(1);
      const overlaps = await page.evaluate(() => {
        type Box = { left: number; top: number; right: number; bottom: number };
        const boxes = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)]
          .filter((element) => element.offsetParent !== null || element.getClientRects().length)
          .map((element) => ({ element, box: element.getBoundingClientRect() as Box }))
          .filter(({ box }) => box.right > box.left && box.bottom > box.top);
        const meet = (a: Box, b: Box) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
        const readout = boxes('a.tile .readout-line');
        const tileText = boxes('a.tile .name, a.tile .status, a.tile .chip');
        const found: string[] = [];
        for (const r of readout) for (const t of tileText) {
          if (meet(r.box, t.box)) found.push(`${r.element.className} over ${t.element.className} of ${t.element.closest('a.tile')!.querySelector('.name')!.textContent}`);
        }
        return { found, readout: readout.length, tileText: tileText.length };
      });
      expect(overlaps.readout, `readout lines at ${width}`).toBeGreaterThanOrEqual(4);
      expect(overlaps.tileText, `one label per tile at ${width}`).toBeGreaterThanOrEqual(4);
      expect(overlaps.found, `overlaps at ${width} × ${height}`).toEqual([]);
    }
    await policy('at two sizes');
  });

  test('the switch can be reached with a finger: a tap turns it on and another off', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true, viewport: { width: 820, height: 1180 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watchPolicy(page);
      await page.goto(fixture.origin + '/');
      await drawing(page, names(4));
      const button = toggle(page);
      await expect(button).toBeVisible();
      expect((await button.boundingBox())!.height, 'touch target').toBeGreaterThanOrEqual(44);
      expect((await button.boundingBox())!.width, 'touch target').toBeGreaterThanOrEqual(44);
      await button.tap();
      await expect(button).toHaveAttribute('aria-pressed', 'true');
      await figuresKnown(page, names(4));
      await button.tap();
      await expect(button).toHaveAttribute('aria-pressed', 'false');
      await expect(page.locator('a.tile .readout')).toHaveCount(0);
      expect(await hook(page)).toMatchObject({ on: false, timers: 0 });
      await policy('after tapping');
    } finally {
      await context.close();
    }
  });
});

test.describe('the readout with no cameras', () => {
  let fixture: RecorderFixture;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(0);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('with no tiles nothing of it runs and I leaves the stored choice alone; a stored "on" takes effect when a camera appears', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await context.addInitScript(() => { if (sessionStorage.getItem('seeded') === null) { localStorage.setItem('sw.grid.readout', '1'); sessionStorage.setItem('seeded', '1'); } });
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await expect(page.getByText('No cameras yet.')).toBeVisible();
    await expect.poll(() => hook(page)).toMatchObject({ on: true, timers: 0 });
    await page.keyboard.press('i');
    await page.waitForTimeout(1_200);
    expect(await hook(page), 'I with no tiles').toEqual({ on: true, timers: 0, ticks: 0 });
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('1');

    const source = await fixture.separateSource();
    await fixture.addCamera('Camera 1', source.endpoints);
    await expect(page.locator('a.tile')).toHaveCount(1, { timeout: 15_000 });
    await drawing(page, ['Camera 1']);
    await expect.poll(() => hook(page)).toMatchObject({ on: true, timers: 1 });
    await figuresKnown(page, ['Camera 1']);
    await policy('after a camera appeared');
  });
});

test.describe('the readout on sixteen tiles', () => {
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

  // The tolerance: each simulated camera sends a steady 15 or 20 pictures a second, so off and on differ only by the
  // machine's scheduling. In ten seconds a tile draws 150 to 200 pictures; 80% of its own figure off leaves room for a
  // busy machine to cost one tile a couple of seconds' worth, while 90% in total, over some 2,400 pictures, would
  // still catch a readout that cost every tile a tenth of its pictures. Rates are compared per second, so the two
  // windows' slightly different lengths do not count. The floor of 50 pictures a tile stays, against both being low.
  test('turning it on costs no tile its pictures: ten seconds on draw at least 90% of ten seconds off in total, and every tile 80% of its own', async ({ context, page }, testInfo) => {
    test.setTimeout(180_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    const all = names(16);
    await expect(page.locator('a.tile')).toHaveCount(16);
    await drawing(page, all, 10, 60_000);
    type Snapshot = { cameras: Record<string, Tile>; pageWorkMs: number };
    const snapshot = () => page.evaluate(() => (window as Window & { swGridPictures?: () => Snapshot }).swGridPictures!());
    const measure = async () => {
      const s0 = await snapshot();
      const t0 = Date.now();
      await page.waitForTimeout(10_000);
      const s1 = await snapshot();
      const ids = Object.keys(s1.cameras).sort();
      const rows = ids.map((id) => {
        const a = s0.cameras[id].stats!, b = s1.cameras[id].stats!;
        return { id, drawn: b.drawn - a.drawn, late: b.late - a.late, dropped: b.dropped - a.dropped, profile: b.profile };
      });
      return { seconds: Math.round((Date.now() - t0) / 100) / 10, pageWorkMs: Math.round((s1.pageWorkMs - s0.pageWorkMs) * 10) / 10, rows };
    };
    await page.waitForTimeout(2_000);
    const off = await measure();
    expect(await hook(page)).toMatchObject({ on: false, timers: 0 });
    await page.keyboard.press('i');
    await figuresKnown(page, all);
    await page.waitForTimeout(2_000);
    const on = await measure();
    const total = (rows: { drawn: number; late: number; dropped: number }[], key: 'drawn' | 'late' | 'dropped') => rows.reduce((sum, row) => sum + row[key], 0);
    const report = {
      browser: testInfo.project.name,
      off: { ...off, drawn: total(off.rows, 'drawn'), late: total(off.rows, 'late'), dropped: total(off.rows, 'dropped') },
      on: { ...on, drawn: total(on.rows, 'drawn'), late: total(on.rows, 'late'), dropped: total(on.rows, 'dropped') },
      totalsLine: (await figures(page)).totals?.text,
    };
    const row = (name: string, m: typeof off, totals: typeof report.off) =>
      `${name} ${m.seconds} s: drawn ${m.rows.map((r) => r.drawn).join(' ')} = ${totals.drawn}, late ${totals.late}, dropped ${totals.dropped}, page ${m.pageWorkMs} ms`;
    console.log(`sixteen tiles in ${testInfo.project.name}\n${row('off', off, report.off)}\n${row('on ', on, report.on)}`);
    await testInfo.attach('sixteen-tile-counters-off-and-on', { body: JSON.stringify(report, null, 2), contentType: 'application/json' });
    for (const [index, item] of off.rows.entries()) expect(item.drawn, `tile ${index + 1} off`).toBeGreaterThan(50);
    for (const [index, item] of on.rows.entries()) expect(item.drawn, `tile ${index + 1} on`).toBeGreaterThan(50);
    const rate = (drawn: number, m: typeof off) => drawn / m.seconds;
    expect(rate(report.on.drawn, on), 'pictures a second on, in total, against 90% of off').toBeGreaterThanOrEqual(0.9 * rate(report.off.drawn, off));
    for (const [index, item] of on.rows.entries()) {
      const before = off.rows.find((other) => other.id === item.id)!;
      expect(rate(item.drawn, on), `tile ${index + 1} on (${item.profile}) against 80% of off (${before.profile})`).toBeGreaterThanOrEqual(0.8 * rate(before.drawn, off));
    }
    expect(Number((await figures(page)).totals?.playing)).toBe(16);
    await policy('with sixteen tiles');
  });
});

/** Below this much room (CSS px) beside the key or the panel, the class chip keeps its dot alone (GridTile.svelte). */
const CHIP_WORD_ROOM = 58;
/** The narrowest the chip's word is drawn when shown: about two letters and the ellipsis (3 em at 11 px). */
const CHIP_WORD_MIN = 33;

/**
 * The first tile's top row: the class chip, its word if shown, the readout's lines, the room the chip has (the row's
 * width less the panel and the gap between them), and whether any of them meet or leave the tile.
 */
function chipBesideReadout(page: Page) {
  return page.evaluate(() => {
    type Box = { left: number; top: number; right: number; bottom: number; width: number };
    const tile = document.querySelector<HTMLElement>('a.tile')!;
    const chip = tile.querySelector<HTMLElement>('[data-activity-chip]')!;
    const words = chip.querySelector<HTMLElement>('.words');
    const wordBox = words?.getBoundingClientRect();
    const panel = tile.querySelector<HTMLElement>('.readout')!;
    const lines = [...tile.querySelectorAll<HTMLElement>('.readout-line')].filter((line) => line.offsetParent !== null);
    const meet = (a: Box, b: Box) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
    const parts = [chip, ...chip.querySelectorAll<HTMLElement>('.dot, .words')].map((element) => element.getBoundingClientRect())
      .filter((box) => box.width > 0);
    const tileBox = tile.getBoundingClientRect();
    const inside = (box: Box) => box.left >= tileBox.left && box.right <= tileBox.right && box.top >= tileBox.top && box.bottom <= tileBox.bottom;
    const row = tile.querySelector<HTMLElement>('.top')!.getBoundingClientRect();
    return {
      width: tileBox.width,
      lines: lines.map((line) => line.innerText),
      room: row.width - panel.getBoundingClientRect().width - 4,
      word: wordBox && wordBox.width > 0 ? { text: words!.textContent, width: wordBox.width, clipped: words!.scrollWidth > words!.clientWidth } : null,
      chipWidth: chip.getBoundingClientRect().width,
      met: lines.flatMap((line) => parts.filter((part) => meet(line.getBoundingClientRect(), part)).map(() => line.innerText)),
      panelMeetsChip: meet(panel.getBoundingClientRect(), chip.getBoundingClientRect()),
      inside: [chip, panel].every((element) => inside(element.getBoundingClientRect())),
    };
  });
}

/** What every chip beside a readout must be: clear of it, inside the tile, and either a word of at least 3 em or the dot alone. */
function expectChipRule(layout: Awaited<ReturnType<typeof chipBesideReadout>>, where: string) {
  expect(layout, where).toMatchObject({ met: [], panelMeetsChip: false, inside: true });
  if (layout.room >= CHIP_WORD_ROOM) {
    expect(layout.word, `the word with ${layout.room} px of room, ${where}`).not.toBeNull();
    expect(layout.word!.width, where).toBeGreaterThanOrEqual(CHIP_WORD_MIN);
  } else {
    expect(layout.word, `the dot alone with ${layout.room} px of room, ${where}`).toBeNull();
    expect(layout.chipWidth, where).toBeLessThanOrEqual(22);
  }
}

test.describe('the readout beside a class chip', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterEach(async () => {
    await fixture?.scriptAnalysis([]);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  /**
   * Opens the grid with a "Mountain lion" walking. The fake detector's every box is a person; `/info` names that class
   * as a species of animal with a long name, so the chip reads "Mountain lion" in the animal colour, as a real one would.
   */
  async function mountainLion(context: BrowserContext, page: Page, width: number, height: number) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.route((url) => url.pathname === '/v0/info', async (route) => {
      const response = await route.fetch();
      const info = await response.json() as Info;
      const person = info.classes.find((entry) => entry.name === 'person')!;
      const animal = info.classes.find((entry) => entry.name === 'animal')!;
      const classes = info.classes.map((entry) => entry.code === person.code ? { code: person.code, name: 'mountain lion', parent: animal.code } : entry);
      await route.fulfill({ response, json: { ...info, classes } });
    });
    await page.setViewportSize({ width, height });
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await drawing(page, names(1));
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([{ from_us: now, to_us: now + 60_000_000, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] }]);
    await expect(page.locator('a.tile [data-activity-chip="Mountain lion"]')).toHaveCount(1, { timeout: 45_000 });
    await page.keyboard.press('i');
    await figuresKnown(page, names(1));
    return policy;
  }

  test('on a 220 px tile a long species name and the full readout never meet: the chip gives way', async ({ context, page }) => {
    test.setTimeout(150_000);
    // One camera fills a 220 px grid area: the narrowest tile with both readout lines and the chip's word.
    const policy = await mountainLion(context, page, 224, 500);
    const layout = await chipBesideReadout(page);
    expect(layout.width).toBeGreaterThanOrEqual(220);
    expect(layout.width).toBeLessThan(230);
    expect(layout.lines).toHaveLength(2);
    // The room depends on the stream the tile plays (the main stream's figures are longer): a word cut short with an
    // ellipsis, or the dot alone, never a sliver.
    expectChipRule(layout, 'opened at 220 px');
    if (layout.word) expect(layout.word).toMatchObject({ text: 'Mountain lion', clipped: true });
    await policy('a species chip beside the readout');
  });

  test('shrunk from a wide tile to 220 px while the main stream plays, the chip keeps its dot alone rather than a sliver of word', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await mountainLion(context, page, 1440, 900);
    const wide = await chipBesideReadout(page);
    expectChipRule(wide, 'wide');
    expect(wide.word).toMatchObject({ text: 'Mountain lion', clipped: false });
    await page.setViewportSize({ width: 224, height: 500 });
    await expect.poll(async () => (await chipBesideReadout(page)).width, { timeout: 10_000 }).toBeLessThan(230);
    await figuresKnown(page, names(1));
    const narrow = await chipBesideReadout(page);
    console.log(`220 px after wide: room ${narrow.room} px, lines ${narrow.lines.join(' | ')}, word ${JSON.stringify(narrow.word)}`);
    expect(narrow.lines).toHaveLength(2);
    expectChipRule(narrow, 'shrunk to 220 px');
    // The main stream's longer figures leave too little room for two letters and the ellipsis.
    expect(narrow.room).toBeLessThan(CHIP_WORD_ROOM);
    await policy('a species chip shrunk beside the readout');
  });
});
