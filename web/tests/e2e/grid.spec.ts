import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import { ASPECT, FILL_MIN_SHOWN, MAX_FILL_ASPECT, fitAll, layout, type PictureFit } from '../../src/ui/grid';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The grid screen against a recorder with simulated cameras. Every context goes through useLoopbackApp before its
// first page, and every browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted.

type Measured = {
  W: number;
  H: number;
  kind?: string;
  mode?: string;
  grid?: { x: number; y: number; w: number; h: number };
  tiles: { id: string; name: string; span: string; x: number; y: number; w: number; h: number; ax: number; ay: number }[];
  areaScrollsX: boolean;
  areaScrollsY: boolean;
  areaScrollHeight: number;
  pageScrolls: boolean;
  /** A phone held upright, whose Fill leaves room empty. */
  phoneUpright: boolean;
};

/**
 * Waits for the grid's first picture, which means its media connection is open: leaving the grid while that
 * connection is still opening closes it before it is established, and WebKit logs that as a console error.
 */
async function pictureUp(page: Page) {
  await expect.poll(() => page.evaluate(() => Object.values(
    (window as Window & { swGridPictures?: () => { cameras: Record<string, { pictured: boolean }> } }).swGridPictures?.().cameras ?? {},
  ).some((camera) => camera.pictured)), { timeout: 30_000 }).toBe(true);
}

/**
 * Waits until the camera screen's live view has drawn its first picture, so its media socket is open before the test
 * leaves it: WebKit reports a socket closed while still connecting on the console, as it does for the grid's.
 */
async function cameraPictureUp(page: Page) {
  await expect.poll(() => page.evaluate(() =>
    (window as Window & { swCameraPicture?: () => { pictured: boolean } }).swCameraPicture?.().pictured ?? false), { timeout: 30_000 }).toBe(true);
}

/** Reads the grid area the page measured and every tile's box, relative to the arrangement and to the area. */
function measure(page: Page): Promise<Measured> {
  return page.evaluate(() => {
    const area = document.querySelector<HTMLElement>('[data-grid-area]');
    if (!area) {
      return { W: 0, H: 0, tiles: [], areaScrollsX: false, areaScrollsY: false, areaScrollHeight: 0, pageScrolls: false, phoneUpright: false };
    }
    const style = getComputedStyle(area);
    const [pl, pr, pt, pb] = [style.paddingLeft, style.paddingRight, style.paddingTop, style.paddingBottom].map(parseFloat);
    const box = area.getBoundingClientRect();
    const left = box.left + area.clientLeft + pl;
    const top = box.top + area.clientTop + pt - area.scrollTop;
    const grid = area.querySelector<HTMLElement>('[data-grid]');
    const g = grid?.getBoundingClientRect();
    const tiles = [...area.querySelectorAll<HTMLElement>('a.tile')].map((tile) => {
      const r = tile.getBoundingClientRect();
      return {
        id: tile.dataset.camera!, name: tile.querySelector('.name')!.textContent!, span: tile.dataset.span!,
        x: r.x - (g?.x ?? 0), y: r.y - (g?.y ?? 0), w: r.width, h: r.height, ax: r.x - left, ay: r.y - top,
      };
    });
    const root = document.documentElement;
    return {
      W: area.clientWidth - pl - pr, H: area.clientHeight - pt - pb, kind: grid?.dataset.kind, mode: grid?.dataset.mode,
      grid: g && { x: g.x - left, y: g.y - top, w: g.width, h: g.height }, tiles,
      areaScrollsX: area.scrollWidth > area.clientWidth + 1, areaScrollsY: area.scrollHeight > area.clientHeight + 1,
      areaScrollHeight: area.scrollHeight - pt - pb,
      pageScrolls: root.scrollHeight > innerHeight + 1 || root.scrollWidth > innerWidth + 1,
      phoneUpright: innerWidth < 600 && innerHeight >= innerWidth,
    };
  });
}

const near = (a: number, b: number, within = 0.5) => Math.abs(a - b) <= within;

/**
 * Everything the grid check asserts about Fit all for `names`, in the catalog's order, with this device's picture
 * setting (Fill unless something else is stored). An empty list passes.
 */
function fitAllProblems(m: Measured, names: readonly string[], pictures: PictureFit = 'fill'): string[] {
  const out: string[] = [];
  const t = m.tiles;
  if (t.length !== names.length) return [`${t.length} tiles drawn, ${names.length} expected`];
  const model = fitAll(names.length, m.W, m.H, { pictures, phoneUpright: m.phoneUpright });
  const mode = model.mode;
  if (m.mode !== mode) out.push(`mode ${m.mode}, model ${mode}`);
  if (pictures === 'fill' && !near(model.width, m.W)) out.push(`${model.width} px wide in an area of ${m.W}`);
  if (pictures === 'fill' && !m.phoneUpright && mode === 'fit' && !near(model.height, m.H)) out.push(`${model.height} px high in an area of ${m.H}`);
  for (let i = 0; i < t.length; i++) {
    if (t[i].name !== names[i]) out.push(`tile ${i} is ${t[i].name}, expected ${names[i]}`);
    for (let j = i + 1; j < t.length; j++) {
      const a = t[i], b = t[j];
      if (a.x < b.x + b.w - 0.5 && b.x < a.x + a.w - 0.5 && a.y < b.y + b.h - 0.5 && b.y < a.y + a.h - 0.5) out.push(`tiles ${i} and ${j} overlap`);
    }
    if (pictures === 'whole' && !near(t[i].w, t[i].h * ASPECT, 1)) out.push(`tile ${i} is ${t[i].w.toFixed(1)}×${t[i].h.toFixed(1)}, not 16:9`);
    if (pictures === 'fill' && m.phoneUpright && (t[i].w < t[i].h * ASPECT * FILL_MIN_SHOWN - 1 || t[i].w > t[i].h * MAX_FILL_ASPECT + 1)) {
      out.push(`tile ${i} is ${t[i].w.toFixed(1)}×${t[i].h.toFixed(1)}, over the crop limit`);
    }
    if (t[i].w < 159.5) out.push(`tile ${i} is ${t[i].w.toFixed(1)} px wide`);
    if (t[i].ax < -0.5 || t[i].ax + t[i].w > m.W + 0.5 || t[i].ay < -0.5) out.push(`tile ${i} is outside the grid area`);
    if (mode === 'fit' && t[i].ay + t[i].h > m.H + 0.5) out.push(`tile ${i} is below the grid area`);
    if (t[i].ay + t[i].h > m.areaScrollHeight + 0.5) out.push(`tile ${i} is below the scrolled area`);
    const expected = model.tiles[i];
    if (!near(t[i].x, expected.x) || !near(t[i].y, expected.y) || !near(t[i].w, expected.w) || !near(t[i].h, expected.h)) {
      out.push(`tile ${i} at ${[t[i].x, t[i].y, t[i].w, t[i].h].map((v) => v.toFixed(1))}, model ${[expected.x, expected.y, expected.w, expected.h].map((v) => v.toFixed(1))}`);
    }
  }
  if (!m.grid || !near(m.grid.w, model.width) || !near(m.grid.h, model.height)) out.push(`arrangement ${m.grid?.w}×${m.grid?.h}, model ${model.width}×${model.height}`);
  else {
    if (!near(m.grid.x, (m.W - model.width) / 2)) out.push(`arrangement not centred across: ${m.grid.x}`);
    const top = mode === 'fit' ? Math.max(0, Math.floor((m.H - model.height) / 2)) : 0;
    if (!near(m.grid.y, top)) out.push(`arrangement at ${m.grid.y}, expected ${top} from the top`);
  }
  if (m.pageScrolls) out.push('the page scrolls');
  if (m.areaScrollsX) out.push('the grid scrolls sideways');
  if (mode === 'fit' && m.areaScrollsY) out.push('fits by the model but the grid scrolls');
  const modelScrolls = model.height > m.H + 0.5;
  if (mode === 'scroll' && m.areaScrollsY !== modelScrolls) {
    out.push(modelScrolls ? 'scrolls by the model but the grid does not' : 'the grid scrolls but the model does not');
  }
  return out;
}

/**
 * Collects content-policy violations, page errors and console errors from before the first page load. The browser
 * logs every failed request: only the statuses a test expects, and only from the recorder's API, are let through.
 */
async function watchPolicy(page: Page, expected: { origin: string; statuses: readonly number[] } = { origin: '', statuses: [] }) {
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
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
}

const VIEWPORTS = [[1440, 900], [1024, 768], [390, 844], [844, 390]] as const;

test.describe('arranging the tiles', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let viewer: Cookie;
  let installation: string;
  const viewerId = randomUUID();

  /** Gives the viewer the first `count` cameras, so the grid shows exactly those. */
  async function share(count: number) {
    const grants = fixture.cameras.slice(0, count).map((camera) => ({ camera_id: camera.id, live: true, playback: true }));
    const current = await fixture.api('GET', '/users/' + viewerId);
    await fixture.user(viewerId, { role: 'viewer', name: 'Grid viewer', grants }, current.etag);
  }

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(16);
    installation = (await fixture.api<Info>('GET', '/info')).value.id;
    admin = await fixture.sessionCookie();
    await fixture.user(viewerId, { role: 'viewer', name: 'Grid viewer', grants: [] });
    viewer = await fixture.sessionCookie(viewerId);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, cookie: Cookie, seed?: string) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    if (seed !== undefined) {
      // Into storage once, before the application's first load; later loads in this tab find it as it was left.
      await context.addInitScript(([key, value]) => {
        if (sessionStorage.getItem('seeded')) return;
        localStorage.setItem(key, value);
        sessionStorage.setItem('seeded', '1');
      }, [`sw.grid.${installation}.${viewerId}`, seed] as const);
    }
  }

  const names = (count: number) => Array.from({ length: count }, (_, index) => `Camera ${index + 1}`);

  test('Fit all takes the whole area with nothing around it, at least 160 px, apart, as the model places them; a phone upright keeps its crop limit', async ({ context, page }) => {
    test.setTimeout(240_000);
    await open(context, page, viewer);
    const policy = await watchPolicy(page);
    await share(1);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    for (const count of [1, 2, 3, 5, 10, 16]) {
      await share(count);
      for (const [width, height] of VIEWPORTS) {
        await page.setViewportSize({ width, height });
        await expect.poll(async () => fitAllProblems(await measure(page), names(count)), {
          message: `${count} cameras at ${width} × ${height}`, timeout: 15_000,
        }).toEqual([]);
        const m = await measure(page);
        expect(m.kind).toBe('fit-all');
        // From edge to edge of the window, one camera too; a phone held upright has 2 px beside the tiles.
        expect(m.W, `${count} at ${width} × ${height}`).toBe(m.phoneUpright ? width - 4 : width);
      }
    }
    await policy('after every size');
  });

  test('with Whole picture kept on this device, Fit all keeps every tile 16:9 as before, and no layout is made', async ({ context, page }) => {
    test.setTimeout(240_000);
    const seed = '{"v":2,"pictures":"whole"}';
    await open(context, page, viewer, seed);
    const policy = await watchPolicy(page);
    await share(1);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    for (const count of [3, 10]) {
      await share(count);
      for (const [width, height] of VIEWPORTS) {
        await page.setViewportSize({ width, height });
        await expect.poll(async () => fitAllProblems(await measure(page), names(count), 'whole'), {
          message: `${count} cameras at ${width} × ${height}`, timeout: 15_000,
        }).toEqual([]);
        expect((await measure(page)).kind).toBe('fit-all');
      }
    }
    expect(await page.evaluate((key) => localStorage.getItem(key), `sw.grid.${installation}.${viewerId}`)).toBe(seed);
    await policy('with Whole picture');
  });

  test('resizing the window from 1440 to 390 px wide and back places the tiles again without a reload', async ({ context, page }) => {
    await open(context, page, viewer);
    const policy = await watchPolicy(page);
    await share(10);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await page.evaluate(() => { (window as Window & { __sameDocument?: boolean }).__sameDocument = true; });
    const boxes: string[] = [];
    for (const width of [1440, 390, 1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      await expect.poll(async () => fitAllProblems(await measure(page), names(10)), { message: `at ${width} px`, timeout: 10_000 }).toEqual([]);
      boxes.push(JSON.stringify((await measure(page)).tiles.map(({ x, y, w, h }) => [x, y, w, h])));
    }
    expect(boxes[0]).toBe(boxes[2]);
    expect(boxes[1]).toBe(boxes[3]);
    expect(boxes[0]).not.toBe(boxes[1]);
    expect(await page.evaluate(() => (window as Window & { __sameDocument?: boolean }).__sameDocument)).toBe(true);
    await policy('after resizing');
  });

  test('a grid area that briefly measures zero keeps its tiles, and places them again when it has a size', async ({ context, page }) => {
    await open(context, page, admin);
    const policy = await watchPolicy(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect.poll(async () => fitAllProblems(await measure(page), names(16))).toEqual([]);
    const before = (await measure(page)).tiles;
    await page.evaluate(() => {
      (window as Window & { __tiles?: Element[] }).__tiles = [...document.querySelectorAll('a.tile')];
      // Through the CSSOM, which the content policy allows: the area collapses to no height at all.
      const area = document.querySelector<HTMLElement>('[data-grid-area]')!;
      area.style.flex = 'none';
      area.style.height = '0px';
      area.style.paddingTop = area.style.paddingBottom = '0px';
    });
    await expect.poll(() => page.evaluate(() => document.querySelector('[data-grid-area]')!.getBoundingClientRect().height)).toBe(0);
    // Two frames for the observer to report it.
    await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
    expect(await page.evaluate(() => {
      const kept = (window as Window & { __tiles?: Element[] }).__tiles!;
      return kept.every((element) => element.isConnected) && document.querySelectorAll('a.tile').length === kept.length;
    })).toBe(true);

    // A short area: the tiles are placed again for it, still the same elements.
    await page.evaluate(() => { document.querySelector<HTMLElement>('[data-grid-area]')!.style.height = '300px'; });
    await expect.poll(async () => (await measure(page)).tiles[0]?.h ?? 0).toBeLessThan(before[0].h - 1);
    await page.evaluate(() => {
      const area = document.querySelector<HTMLElement>('[data-grid-area]')!;
      area.style.flex = area.style.height = area.style.paddingTop = area.style.paddingBottom = '';
    });
    await expect.poll(async () => fitAllProblems(await measure(page), names(16))).toEqual([]);
    expect((await measure(page)).tiles).toEqual(before);
    expect(await page.evaluate(() => {
      const kept = (window as Window & { __tiles?: Element[] }).__tiles!;
      const now = [...document.querySelectorAll('a.tile')];
      return now.length === kept.length && now.every((element) => kept.includes(element));
    })).toBe(true);
    await policy('after the area measured zero');
  });

  test('the grid clears the bottom safe area held either way and on a tablet, and the tab bar in phone portrait', async ({ context, page }) => {
    await open(context, page, viewer);
    const policy = await watchPolicy(page);
    await share(10);
    await page.goto(fixture.origin + '/');
    for (const [width, height, tabBar] of [[390, 844, true], [844, 390, false], [1024, 768, false], [768, 1024, false], [1440, 900, false]] as const) {
      await page.setViewportSize({ width, height });
      await expect.poll(async () => fitAllProblems(await measure(page), names(10)), { message: `${width} × ${height}` }).toEqual([]);
      // A browser here cannot be given a safe-area inset, so the rule in force for the grid screen at this size is
      // read through the CSSOM: its bottom padding must hold the inset (and the tab bar's height in phone portrait).
      const found = await page.evaluate(() => {
        const screen = document.querySelector<HTMLElement>('main[data-screen="grid"]')!;
        let padding = '';
        const walk = (rules: CSSRuleList) => {
          for (const rule of rules) {
            if (rule instanceof CSSMediaRule) { if (matchMedia(rule.conditionText).matches) walk(rule.cssRules); }
            else if (rule instanceof CSSStyleRule && screen.matches(rule.selectorText)) {
              // A shorthand holding env() keeps its longhands unresolved, so its bottom part is read from its text.
              const shorthand = rule.style.getPropertyValue('padding').match(/[^\s(]+(\([^)]*\))?/g) ?? [];
              const value = rule.style.getPropertyValue('padding-bottom') || shorthand[2] || shorthand[0] || '';
              if (value) padding = value;
            }
          }
        };
        for (const sheet of document.styleSheets) walk(sheet.cssRules);
        const area = document.querySelector('[data-grid-area]')!.getBoundingClientRect();
        const bar = document.querySelector('nav.tabbar');
        const barTop = bar && getComputedStyle(bar).display !== 'none' ? bar.getBoundingClientRect().top : null;
        return { padding, areaBottom: area.bottom, barTop };
      });
      expect(found.padding, `${width} × ${height}`).toContain('env(safe-area-inset-bottom)');
      expect(found.padding.includes('--sw-tabbar'), `${width} × ${height}`).toBe(tabBar);
      // With no inset here, the area ends at the tab bar's top in phone portrait and at the bottom of the window otherwise.
      expect(Math.abs(found.areaBottom - (tabBar ? found.barTop! : height)), `${width} × ${height}`).toBeLessThanOrEqual(0.5);
    }
    await policy('at every size');
  });

  for (const pictures of ['fill', 'whole'] as const) {
    test(`the saved layout from the design (${pictures === 'fill' ? 'version 1 data, read as Fill' : 'Whole picture'}): three columns at 1440 × 900, two at 390 px, and storage left as it was`, async ({ context, page }) => {
      await share(10);
      const ids = fixture.cameras.slice(0, 10).map((camera) => camera.id);
      const fields = `"cols":3,"order":${JSON.stringify(ids)},"spans":{"${ids[0]}":[2,2],"${ids[1]}":[1,2]},"frames":{"${ids[1]}":[0.35,0.5]}`;
      const seed = pictures === 'fill' ? `{"v":1,${fields}}` : `{"v":2,"pictures":"whole",${fields}}`;
      await open(context, page, viewer, seed);
      const policy = await watchPolicy(page);
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(fixture.origin + '/');
      await expect(page.locator('a.tile')).toHaveCount(10);

      let m = await measure(page);
      expect(m.kind).toBe('layout');
      expect(m.tiles.map((tile) => tile.id)).toEqual(ids);
      expect(m.tiles.map((tile) => tile.span)).toEqual(['2×2', '1×2', ...Array(8).fill('1×1')]);
      const cells = m.tiles.slice(2);
      if (pictures === 'whole') {
        // The design's numbers: five rows of 300 × 169 cells in a grid 904 px wide, centred.
        expect(m.mode).toBe('fit');
        for (const cell of cells) expect([Math.round(cell.w), Math.round(cell.h)]).toEqual([300, 169]);
        expect([Math.round(m.tiles[0].w), Math.round(m.tiles[0].h)]).toEqual([602, 340]);
        expect([Math.round(m.tiles[1].w), Math.round(m.tiles[1].h)]).toEqual([300, 340]);
        expect(Math.round(m.grid!.w)).toBe(904);
      } else {
        // Filled: the whole 1440 × 856, five rows of 170 px, the two cameras of the last row sharing its width.
        expect(m.mode).toBe('fit');
        for (const cell of cells.slice(0, 6)) expect([Math.round(cell.w), Math.round(cell.h)]).toEqual([479, 170]);
        for (const cell of cells.slice(6)) expect([Math.round(cell.w), Math.round(cell.h)]).toEqual([719, 170]);
        expect([Math.round(m.tiles[0].w), Math.round(m.tiles[0].h)]).toEqual([959, 341]);
        expect([Math.round(m.tiles[1].w), Math.round(m.tiles[1].h)]).toEqual([479, 341]);
        expect([Math.round(m.grid!.w), Math.round(m.grid!.h)]).toEqual([1440, 856]);
        expect(m.areaScrollsY).toBe(false);
      }
      // Exactly where the model puts them for the area the page measured, centred across, and down when it fits.
      const model = layout([{ cs: 2, rs: 2 }, { cs: 1, rs: 2 }, ...Array(8).fill({ cs: 1, rs: 1 })], 3, m.W, m.H, { pictures });
      m.tiles.forEach((tile, index) => {
        const expected = model.tiles[index];
        expect([tile.x, tile.y, tile.w, tile.h].map((v, k) => near(v, [expected.x, expected.y, expected.w, expected.h][k])), `tile ${index}`).toEqual([true, true, true, true]);
      });
      expect(near(m.grid!.x, (m.W - model.width) / 2)).toBe(true);
      expect(near(m.grid!.y, model.mode === 'fit' ? Math.floor((m.H - model.height) / 2) : 0)).toBe(true);

      await page.setViewportSize({ width: 390, height: 844 });
      await expect.poll(async () => (await measure(page)).grid?.w ?? 0).toBeLessThan(390);
      m = await measure(page);
      const narrow = layout([{ cs: 2, rs: 2 }, { cs: 1, rs: 2 }, ...Array(8).fill({ cs: 1, rs: 1 })], 3, m.W, m.H, { pictures, phoneUpright: true });
      expect(narrow.cols).toBe(2);
      expect(m.tiles.map((tile) => tile.span).slice(0, 2)).toEqual(['2×2', '1×2']);
      // The 2×2 across both columns, the 1×2 two rows tall.
      expect(near(m.tiles[0].w, m.grid!.w)).toBe(true);
      expect(near(m.tiles[0].x, 0)).toBe(true);
      const cell = m.tiles[2];
      expect(near(m.tiles[1].h, cell.h * 2 + 2)).toBe(true);
      expect(near(m.tiles[1].w, cell.w)).toBe(true);
      m.tiles.forEach((tile, index) => {
        const expected = narrow.tiles[index];
        expect([tile.x, tile.y, tile.w, tile.h].map((v, k) => near(v, [expected.x, expected.y, expected.w, expected.h][k])), `tile ${index}`).toEqual([true, true, true, true]);
      });
      if (pictures === 'fill') expect(near(m.grid!.w, m.W)).toBe(true);
      expect(m.pageScrolls).toBe(false);
      expect(m.areaScrollsX).toBe(false);

      const stored = await page.evaluate((key) => localStorage.getItem(key), `sw.grid.${installation}.${viewerId}`);
      expect(stored).toBe(seed);
      await policy('with the saved layout');
    });
  }

  test('on a saved layout that packs a later camera first, the key 1 and Tab follow the tiles as drawn', async ({ context, page, browserName }) => {
    await share(4);
    const ids = fixture.cameras.slice(0, 4).map((camera) => camera.id);
    // Three columns, the third camera 2×2: packing puts it top left, the first two beside it, the fourth below.
    const seed = JSON.stringify({ v: 1, cols: 3, order: ids, spans: { [ids[2]]: [2, 2] } });
    await open(context, page, viewer, seed);
    const policy = await watchPolicy(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    await page.evaluate(() => { (window as Window & { __sameDocument?: boolean }).__sameDocument = true; });

    // Reading order from the boxes on screen: by top edge, then by left edge.
    const m = await measure(page);
    const drawn = [...m.tiles].sort((a, b) => (Math.abs(a.y - b.y) > 0.5 ? a.y - b.y : a.x - b.x)).map((tile) => tile.id);
    expect(drawn).toEqual([ids[2], ids[0], ids[1], ids[3]]);
    const tile = (id: string) => page.locator(`a.tile[data-camera="${id}"]`);
    for (const [index, id] of drawn.entries()) {
      await expect(tile(id)).toHaveAttribute('aria-keyshortcuts', String(index + 1));
      await expect(tile(id).locator('.key')).toHaveText(String(index + 1));
    }

    await pictureUp(page);
    await page.locator('body').press('1');
    await expect(page).toHaveURL(fixture.origin + '/camera/' + drawn[0]);
    await cameraPictureUp(page);
    await page.goBack();
    await expect(page.locator('a.tile')).toHaveCount(4);

    await tile(drawn[0]).focus();
    const visited = [drawn[0]];
    // Safari's Tab skips links unless Option is held, as WebKit's does here.
    const tab = browserName === 'webkit' ? 'Alt+Tab' : 'Tab';
    for (let step = 1; step < drawn.length; step++) {
      await page.keyboard.press(tab);
      visited.push(await page.evaluate(() => (document.activeElement as HTMLElement | null)?.dataset.camera ?? ''));
    }
    expect(visited).toEqual(drawn);
    // The focused tile alone has the lighter name bar a hovered one has, and no line round it.
    const looks = await page.evaluate((focused) => [...document.querySelectorAll<HTMLElement>('a.tile')].map((element) => ({
      focused: element.dataset.camera === focused, bar: getComputedStyle(element.querySelector('.foot')!).backgroundImage,
      line: getComputedStyle(element, '::before').boxShadow, ring: getComputedStyle(element).boxShadow,
    })), drawn.at(-1)!);
    const rest = new Set(looks.filter((tile) => !tile.focused).map((tile) => tile.bar));
    expect(rest.size).toBe(1);
    expect(looks.filter((tile) => tile.focused).map((tile) => rest.has(tile.bar))).toEqual([false]);
    expect(looks.every((tile) => tile.line === 'none' && tile.ring === 'none')).toBe(true);
    expect(await page.evaluate(() => (window as Window & { __sameDocument?: boolean }).__sameDocument)).toBe(true);
    await policy('with a layout that packs a later camera first');
  });

  test('a stored value that is not a layout gives Fit all and is left as it was', async ({ context, page }) => {
    await share(5);
    const seed = '{"v":1,"cols":9,"order":[]}';
    await open(context, page, viewer, seed);
    const policy = await watchPolicy(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect.poll(async () => fitAllProblems(await measure(page), names(5))).toEqual([]);
    expect((await measure(page)).kind).toBe('fit-all');
    expect(await page.evaluate((key) => localStorage.getItem(key), `sw.grid.${installation}.${viewerId}`)).toBe(seed);
    await policy('with a value that is not a layout');
  });

  test('a click, Enter or Space on a tile, and the keys 1 and 0, open the right camera; a key with a modifier does nothing', async ({ context, page }) => {
    await open(context, page, admin);
    const policy = await watchPolicy(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect.poll(async () => fitAllProblems(await measure(page), names(16))).toEqual([]);
    await page.evaluate(() => { (window as Window & { __sameDocument?: boolean }).__sameDocument = true; });
    const id = (name: string) => fixture.cameras.find((camera) => camera.name === name)!.id;
    const tile = (name: string) => page.locator(`a.tile[data-camera="${id(name)}"]`);
    const lands = async (name: string) => {
      await expect(page).toHaveURL(fixture.origin + '/camera/' + id(name));
      await expect(page.locator('main[data-screen="camera"]')).toBeVisible();
      await cameraPictureUp(page);
      await page.goBack();
      await expect(page).toHaveURL(fixture.origin + '/');
      await expect(page.locator('a.tile')).toHaveCount(16);
      await pictureUp(page);
    };

    // A healthy camera has a link named for the camera, and its state for a screen reader alone.
    await expect(tile('Camera 3')).toHaveAttribute('href', '/camera/' + id('Camera 3'));
    await expect(tile('Camera 3')).toHaveAttribute('data-tone', 'live');
    await expect(tile('Camera 3')).toHaveAccessibleName('Camera 3, Live');
    await pictureUp(page);
    await tile('Camera 3').click();
    await lands('Camera 3');

    await tile('Camera 2').focus();
    await page.keyboard.press('Enter');
    await lands('Camera 2');

    await tile('Camera 4').focus();
    await page.keyboard.press(' ');
    await lands('Camera 4');

    await page.keyboard.press('1');
    await lands('Camera 1');
    await page.keyboard.press('0');
    await lands('Camera 10');

    for (const chord of ['Alt+5', 'Control+5', 'Meta+5', 'Shift+5']) {
      await page.keyboard.press(chord);
      await page.waitForTimeout(150);
      await expect(page, chord).toHaveURL(fixture.origin + '/');
    }

    // A digit typed into a field opens nothing. No screen has a field while the grid is up, so the test adds a text
    // field and an editable element to the page for the length of this check.
    await page.evaluate(() => {
      const main = document.querySelector('main[data-screen="grid"]')!;
      const input = Object.assign(document.createElement('input'), { type: 'text', id: 'typed-field' });
      const editor = Object.assign(document.createElement('div'), { id: 'typed-editor', contentEditable: 'true' });
      main.append(input, editor);
    });
    for (const field of ['#typed-field', '#typed-editor']) {
      await page.locator(field).focus();
      await page.keyboard.type('1');
      await page.waitForTimeout(150);
      await expect(page, field).toHaveURL(fixture.origin + '/');
    }
    await expect(page.locator('#typed-field')).toHaveValue('1');
    await expect(page.locator('#typed-editor')).toHaveText('1');
    await page.evaluate(() => { document.getElementById('typed-field')?.remove(); document.getElementById('typed-editor')?.remove(); });

    // Hovering shows the tile's number key; the eleventh tile has none.
    await expect(tile('Camera 2').locator('.key')).toBeHidden();
    await tile('Camera 2').hover();
    await expect(tile('Camera 2').locator('.key')).toBeVisible();
    await expect(tile('Camera 2').locator('.key')).toHaveText('2');
    await expect(tile('Camera 10').locator('.key')).toHaveText('0');
    await expect(tile('Camera 10')).toHaveAttribute('aria-keyshortcuts', '0');
    await expect(tile('Camera 11').locator('.key')).toHaveCount(0);

    expect(await page.evaluate(() => (window as Window & { __sameDocument?: boolean }).__sameDocument)).toBe(true);
    await policy('after opening cameras');
  });

  test('someone else signing in from the sheet never sees the cameras of the person whose session ended', async ({ context, page }) => {
    // Its own browser session for the admin, so revoking it leaves the other tests' cookie alone.
    await open(context, page, await fixture.sessionCookie());
    const policy = await watchPolicy(page, { origin: fixture.origin, statuses: [401] });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect.poll(async () => fitAllProblems(await measure(page), names(16))).toEqual([]);

    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(sheet).toBeVisible({ timeout: 10_000 });
    await expect(page.locator('a.tile')).toHaveCount(16);

    // From here on, every change to the page is checked: once the sheet has gone, no tile and no camera name.
    await page.evaluate((cameraNames) => {
      const seen: string[] = [];
      (window as Window & { __leaks?: string[] }).__leaks = seen;
      const check = () => {
        if (document.querySelector('[role="dialog"]')) return;
        const tiles = document.querySelectorAll('a.tile').length;
        const text = document.body.textContent ?? '';
        const labels = [...document.querySelectorAll('[aria-label]')].map((element) => element.getAttribute('aria-label')).join('\n');
        const names = cameraNames.filter((name) => new RegExp(`\\b${name}\\b`).test(text + '\n' + labels));
        if (tiles || names.length) seen.push(`${tiles} tiles, names ${names.join(', ')}`);
      };
      new MutationObserver(check).observe(document, { subtree: true, childList: true, characterData: true, attributes: true });
    }, names(16));

    const other = randomUUID();
    await fixture.user(other, { role: 'viewer', name: 'Someone else', grants: [] });
    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation(other));
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
    await expect(page.getByText('No cameras are shared with you yet.', { exact: true })).toBeVisible({ timeout: 10_000 });
    await expect(page.locator('a.tile')).toHaveCount(0);
    expect(await page.evaluate(() => (window as Window & { __leaks?: string[] }).__leaks)).toEqual([]);
    await policy('after someone else signed in from the sheet');
  });

  test('a camera added on the recorder gets its tile without a reload, and a removed one loses it', async ({ context, page }) => {
    await open(context, page, admin);
    const policy = await watchPolicy(page);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect.poll(async () => fitAllProblems(await measure(page), names(16))).toEqual([]);
    await page.evaluate(() => { (window as Window & { __sameDocument?: boolean }).__sameDocument = true; });

    const added = await fixture.addCamera('Camera 17', fixture.cameras[0].config.endpoints as { main: string; sub: string });
    await expect.poll(async () => fitAllProblems(await measure(page), names(17)), { timeout: 10_000 }).toEqual([]);
    expect((await measure(page)).tiles.at(-1)?.id).toBe(added.id);

    await fixture.removeCamera(fixture.cameras.findIndex((camera) => camera.id === added.id));
    await expect.poll(async () => fitAllProblems(await measure(page), names(16)), { timeout: 10_000 }).toEqual([]);
    expect(await page.evaluate(() => (window as Window & { __sameDocument?: boolean }).__sameDocument)).toBe(true);
    await policy('after a camera came and went');
  });
});

test.describe('tile states', () => {
  // Every test here puts back what it changes, so each passes on its own and when retried.
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(2);
    admin = await fixture.sessionCookie();
  });

  /** Runs `body` with a camera of its own, removed afterwards whatever happens. */
  async function withCamera(name: string, endpoints: { main: string; sub: string }, body: () => Promise<void>) {
    const added = await fixture.addCamera(name, endpoints);
    try {
      await body();
    } finally {
      await fixture.removeCamera(fixture.cameras.indexOf(added));
    }
  }

  test.afterAll(async () => {
    await fixture?.close();
  });

  const tile = (page: Page, name: string) => page.locator('a.tile', { has: page.locator('.name', { hasText: new RegExp(`^${name}$`) }) });

  test.beforeEach(async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test('a camera whose source stops has a status mark at both widths and reports its age once a second', async ({ page }) => {
    test.setTimeout(90_000);
    const policy = await watchPolicy(page);
    const events: string[] = [];
    page.on('websocket', (socket) => {
      if (socket.url().includes('/v0/events')) socket.on('framereceived', (frame) => events.push(String(frame.payload)));
    });
    // A source of its own, so stopping it touches no other camera, and a retry starts again from a live picture.
    const source = await fixture.separateSource();
    try {
      await withCamera('Camera 3', source.endpoints, async () => {
        await page.goto(fixture.origin + '/');
        const camera = tile(page, 'Camera 3');
        await expect(camera).toHaveAttribute('data-tone', 'live', { timeout: 20_000 });
        await expect(camera.locator('.status')).toHaveCount(0);

        await source.stop();
        await expect(camera).toHaveAttribute('data-tone', 'slow', { timeout: 20_000 });
        const mark = camera.locator('.status');
        await expect(mark).toHaveAttribute('title', /^Stalled for \d+s$/);
        await expect(mark).toBeVisible();
        await expect(camera).toHaveAccessibleName(/^Camera 3, Stalled for \d+s$/);

        // The duration counts up no more than once a second and not at all while the tab is hidden, while health keeps
        // arriving: Camera 2's address switched between its own source and Camera 1's, over and over, in the
        // background, so it connects again each time and its tile's state changes (turning it off would make it
        // Disabled, and take its tile away); and a camera with no tile switched between Hidden and Disabled, whose
        // health changes at every switch, so health arrives in every spell.
        const quiet = await fixture.addCamera('Camera 5', await fixture.silentEndpoint(), 'off');
        await fixture.setCameraState(quiet.id, 'hidden');
        await expect(page.locator('a.tile')).toHaveCount(3);
        const id3 = (await camera.getAttribute('data-camera'))!;
        const id2 = (await tile(page, 'Camera 2').getAttribute('data-camera'))!;
        await page.evaluate(([id3, id2]) => {
          const w = window as Window & { __watch?: unknown };
          const tile3 = document.querySelector(`a.tile[data-camera="${id3}"]`)!;
          const tile2 = () => document.querySelector(`a.tile[data-camera="${id2}"]`)!;
          // The status title reports the stall and the age of the last picture.
          const words = () => tile3.querySelector('.status')?.getAttribute('title');
          const watch = { tile3, style3: tile3.getAttribute('style'), changes: [] as number[], tones: [] as string[], grid: 0, last: words(), tone: tile2().getAttribute('data-tone') };
          new MutationObserver(() => {
            watch.grid++;
            if (words() !== watch.last) { watch.last = words(); watch.changes.push(performance.now()); }
            const tone = tile2().getAttribute('data-tone');
            if (tone !== watch.tone) { watch.tone = tone; watch.tones.push(tone ?? ''); }
          }).observe(document.querySelector('[data-grid]')!, { subtree: true, characterData: true, childList: true, attributes: true });
          w.__watch = watch;
        }, [id3, id2] as const);
        type Watch = { changes: number[]; tones: string[]; grid: number };
        const read = () => page.evaluate(() => {
          const watch = (window as Window & { __watch?: Watch }).__watch!;
          return { changes: [...watch.changes], tones: [...watch.tones], grid: watch.grid };
        });
        const healthFrames = () => events.filter((frame) => frame.includes('"health"')).length;
        let toggling = true;
        const real = fixture.cameras[1].config.endpoints as { main: string; sub: string };
        const other = fixture.cameras[0].config.endpoints as { main: string; sub: string };
        const toggler = (async () => {
          for (let away = true; toggling; away = !away) {
            await fixture.updateCamera(1, { endpoints: away ? other : real });
            await new Promise((done) => setTimeout(done, 600));
          }
        })();
        const switcher = (async () => {
          for (let off = true; toggling; off = !off) {
            await fixture.setCameraState(quiet.id, off ? 'disabled' : 'hidden');
            await new Promise((done) => setTimeout(done, 200));
          }
        })();
        let visible: Watch, hidden: Watch, shown: Watch, frames: number[];
        try {
          const f0 = healthFrames();
          const v0 = await read();
          await page.waitForTimeout(2_500);
          const v1 = await read();
          const f1 = healthFrames();
          await page.evaluate(() => {
            Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
            document.dispatchEvent(new Event('visibilitychange'));
          });
          const h0 = await read();
          await page.waitForTimeout(2_500);
          const h1 = await read();
          const f2 = healthFrames();
          await page.evaluate(() => {
            Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
            document.dispatchEvent(new Event('visibilitychange'));
          });
          await page.waitForTimeout(150);
          const s1 = await read();
          const since = (a: Watch, b: Watch): Watch => ({ changes: b.changes.slice(a.changes.length), tones: b.tones.slice(a.tones.length), grid: b.grid - a.grid });
          visible = since(v0, v1);
          hidden = since(h0, h1);
          shown = since(h1, s1);
          frames = [f1 - f0, f2 - f1];
        } finally {
          toggling = false;
          await Promise.all([toggler, switcher]);
          await fixture.updateCamera(1, { endpoints: real });
          await fixture.removeCamera(fixture.cameras.indexOf(quiet));
        }
        // Health did arrive in both spells.
        expect(frames[0]).toBeGreaterThan(0);
        expect(frames[1]).toBeGreaterThan(0);
        expect(visible.changes.length).toBeGreaterThanOrEqual(1);
        expect(visible.changes.length).toBeLessThanOrEqual(3);
        visible.changes.slice(1).forEach((time, index) => expect(time - visible.changes[index]).toBeGreaterThan(900));
        // Camera 2's state was drawn as it changed while the tab showed.
        expect(visible.tones.length).toBeGreaterThan(0);
        // Hidden: nothing on any tile was redrawn.
        expect(hidden).toEqual({ changes: [], tones: [], grid: 0 });
        // Shown again: caught up at once.
        expect(shown.changes.length).toBeGreaterThanOrEqual(1);
        // The tile is the same element, at the same box, after all that health.
        expect(await page.evaluate(([id3]) => {
          const watch = (window as Window & { __watch?: { tile3: Element; style3: string | null } }).__watch!;
          const now = document.querySelector(`a.tile[data-camera="${id3}"]`);
          return { same: now === watch.tile3, style: now?.getAttribute('style') === watch.style3 };
        }, [id3] as const)).toEqual({ same: true, style: true });

        // Three cameras in a 600 × 200 window are one row of 197 px tiles (in Fill, a 420 × 280 window widens the lone
        // tile of 2 · 1 to 272 px).
        await page.setViewportSize({ width: 600, height: 200 });
        await expect.poll(async () => Math.round((await camera.boundingBox())!.width)).toBeLessThan(220);
        await expect(mark).toBeVisible();
        // By now the stall has lasted 10 s: offline.
        await expect(camera).toHaveAccessibleName(/^Camera 3, (Stalled for \d+s|Offline\. No picture for \d+s, last .+)$/);

        await page.setViewportSize({ width: 1440, height: 900 });
        await expect(mark).toBeVisible();
        await policy('with a stalled camera');
      });
    } finally {
      await source.stop();
    }
  });

  test('a camera still connecting says so', async ({ page }) => {
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(2);
    // An endpoint that accepts and never answers: the recorder says connecting until it gives up on it.
    await withCamera('Camera 4', await fixture.silentEndpoint(), async () => {
      const camera = tile(page, 'Camera 4');
      await expect(camera.locator('.status')).toHaveAttribute('title', 'Connecting', { timeout: 10_000 });
      await expect(camera).toHaveAttribute('data-tone', 'slow');
      await expect(camera.locator('.status')).toHaveClass(/pulse/);
      // The dot pulses: its animation runs.
      expect(await camera.locator('.status .dot').evaluate((dot) => {
        const style = getComputedStyle(dot);
        return { name: style.animationName, state: style.animationPlayState, count: style.animationIterationCount };
      })).toEqual({ name: expect.stringMatching(/pulse/), state: 'running', count: 'infinite' });
      await expect(camera).toHaveAccessibleName('Camera 4, Connecting');
      await policy('with a camera connecting');
    });
    await expect(page.locator('a.tile')).toHaveCount(2);
  });

  test('a camera disabled leaves the grid and asks for no picture, and comes back to its place when active again', async ({ page }) => {
    const policy = await watchPolicy(page);
    // A live tile's first picture now comes within a fraction of a second, so whether its sheen ran before then is
    // recorded in the page from the first load, at every change of a tile's classes.
    await page.addInitScript(() => {
      const ran: Record<string, boolean> = {};
      (window as Window & { __sheenRan?: Record<string, boolean> }).__sheenRan = ran;
      new MutationObserver(() => {
        for (const tile of document.querySelectorAll<HTMLElement>('a.tile.waiting')) {
          const frame = tile.querySelector('.frame');
          if (frame && !tile.querySelector('canvas.shown') && getComputedStyle(frame).animationName !== 'none') ran[tile.dataset.camera!] = true;
        }
      }).observe(document, { subtree: true, childList: true, attributes: true, attributeFilter: ['class'] });
    });
    await page.goto(fixture.origin + '/');
    const camera = tile(page, 'Camera 1');
    await expect(camera).toHaveAttribute('data-tone', 'live', { timeout: 20_000 });
    // A picture may still come to a live tile: the sheen runs until it does.
    await expect(camera.locator('canvas.shown')).toHaveCount(1, { timeout: 20_000 });
    const id = (await camera.getAttribute('data-camera'))!;
    expect(await page.evaluate((id) => (window as Window & { __sheenRan?: Record<string, boolean> }).__sheenRan![id], id)).toBe(true);
    const order = () => page.locator('a.tile').evaluateAll((tiles) => tiles.map((t) => t.getAttribute('data-camera')));
    const before = await order();
    // `enabled: false` from an older editor makes the camera Disabled: it has no tile
    // (4.3), and no picture is asked for it, also after a reload.
    const pictures = () => page.evaluate((id) => {
      const read = (window as Window & { swGridPictures?: () => { cameras: Record<string, unknown> } }).swGridPictures;
      return read?.().cameras[id] ?? null;
    }, id);
    try {
      await fixture.updateCamera(0, { enabled: false });
      await expect(page.locator(`a.tile[data-camera="${id}"]`)).toHaveCount(0, { timeout: 10_000 });
      await expect(page.locator('a.tile')).toHaveCount(1);
      await page.reload();
      await expect(page.locator('a.tile')).toHaveCount(1);
      await page.waitForTimeout(500);
      await expect(page.locator(`a.tile[data-camera="${id}"]`)).toHaveCount(0);
      expect(await pictures()).toBeNull();
      await policy('with a camera disabled');
    } finally {
      await fixture.updateCamera(0, { enabled: true });
    }
    // Active again: back in its place, live.
    await expect(camera).toHaveAttribute('data-tone', 'live', { timeout: 20_000 });
    expect(await order()).toEqual(before);
  });

  test('a long name stays on one line, cut with an ellipsis', async ({ page }) => {
    const policy = await watchPolicy(page);
    // Two cameras in a 224 × 500 window are one above the other, 220 px wide.
    await page.setViewportSize({ width: 224, height: 500 });
    await page.goto(fixture.origin + '/');
    const long = 'The camera over the side gate by the old woodpile';
    await fixture.rename(1, long);
    try {
      const name = tile(page, long).locator('.name');
      await expect(name).toBeVisible({ timeout: 10_000 });
      const box = await name.evaluate((element) => {
        const style = getComputedStyle(element);
        return { overflows: element.scrollWidth > element.clientWidth, height: element.getBoundingClientRect().height,
          lineHeight: parseFloat(style.fontSize) * 1.4, whiteSpace: style.whiteSpace, textOverflow: style.textOverflow };
      });
      expect(box.overflows).toBe(true);
      expect(box.whiteSpace).toBe('nowrap');
      expect(box.textOverflow).toBe('ellipsis');
      expect(box.height).toBeLessThan(box.lineHeight * 1.5);
    } finally {
      await fixture.rename(1, 'Camera 2');
    }
    await expect(tile(page, 'Camera 2')).toBeVisible();
    await policy('with a long name');
  });

  test('when the session ends the sheet comes up over the same tiles with their names and no state, and signing in brings the state back', async ({ context, page }) => {
    // Its own browser session, so revoking it leaves the other tests' cookie alone.
    await context.clearCookies();
    await context.addCookies([await fixture.sessionCookie()]);
    const policy = await watchPolicy(page, { origin: fixture.origin, statuses: [401] });
    const sockets: { url: string; closed: () => boolean }[] = [];
    page.on('websocket', (socket) => sockets.push({ url: socket.url(), closed: () => socket.isClosed() }));
    await page.goto(fixture.origin + '/');
    const camera1 = tile(page, 'Camera 1');
    await expect(camera1).toHaveAttribute('data-tone', 'live', { timeout: 10_000 });
    await expect.poll(() => sockets.filter((socket) => socket.url.includes('/v0/events') && !socket.closed()).length).toBe(1);
    const boxes = async () => (await measure(page)).tiles.map(({ id, name, x, y, w, h }) => ({ id, name, x, y, w, h }));
    const before = await boxes();
    expect(before.length).toBe(2);

    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(sheet).toBeVisible({ timeout: 10_000 });

    expect(await boxes()).toEqual(before);
    await expect(page.locator('a.tile .status')).toHaveCount(0);
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(0);
    await expect(camera1).toHaveAccessibleName('Camera 1');
    await expect(page.getByText('No cameras yet.')).toHaveCount(0);
    await expect(page.getByText('No cameras are shared with you yet.')).toHaveCount(0);
    expect(sockets.filter((socket) => socket.url.includes('/v0/events') && !socket.closed())).toEqual([]);
    // The tiles behind cannot be operated, by key or otherwise.
    expect(await camera1.evaluate((element) => element.closest('[inert]') !== null)).toBe(true);
    await page.keyboard.press('Escape');
    await page.locator('body').press('1');
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(sheet).toBeVisible();
    await policy('with the sheet up');

    const code = await fixture.invitation();
    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(code);
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
    // Every tile has its state again.
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(before.length, { timeout: 10_000 });
    expect(await boxes()).toEqual(before);
    await expect.poll(() => sockets.filter((socket) => socket.url.includes('/v0/events') && !socket.closed()).length).toBe(1);
    await policy('after signing in again');
  });
});

test.describe('no cameras', () => {
  let fixture: RecorderFixture;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(0);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test.beforeEach(async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await page.setViewportSize({ width: 1440, height: 900 });
  });

  test('an admin with an empty catalog is told how to add one, with the way to Settings → Cameras', async ({ context, page }) => {
    await context.addCookies([await fixture.sessionCookie()]);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    const grid = page.locator('main[data-screen="grid"]');
    await expect(grid.getByText('No cameras yet.', { exact: true })).toBeVisible();
    await expect(grid.getByText('Add one in Settings → Cameras.', { exact: true })).toBeVisible();
    await expect(grid.getByText('No cameras are shared with you yet.')).toHaveCount(0);
    await expect(page.locator('a.tile')).toHaveCount(0);
    await expect(page.getByRole('heading', { level: 1, name: 'Cameras' })).toBeAttached();
    const add = grid.getByRole('link', { name: 'Add a camera' });
    await expect(add).toHaveAttribute('href', '/settings/cameras');
    await policy('with no cameras');
    await add.click();
    await expect(page).toHaveURL(fixture.origin + '/settings/cameras');
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
  });

  test('a viewer with nothing shared is told to ask the owner, with no way to add one', async ({ context, page }) => {
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Empty viewer', grants: [] });
    await context.addCookies([await fixture.sessionCookie(viewer)]);
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    const grid = page.locator('main[data-screen="grid"]');
    await expect(grid.getByText('No cameras are shared with you yet.', { exact: true })).toBeVisible();
    await expect(grid.getByText('Ask the owner.', { exact: true })).toBeVisible();
    await expect(grid.getByText('No cameras yet.')).toHaveCount(0);
    await expect(grid.getByRole('link')).toHaveCount(0);
    await policy('with nothing shared');
  });
});
