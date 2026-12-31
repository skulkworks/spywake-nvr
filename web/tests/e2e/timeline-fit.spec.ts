import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The grid with the all-cameras timeline open fits the window (TIMELINEFIT): the picture is flush with the top of the
// area under the top bar, and the whole timeline is inside the window. Measured with element bounds only; no
// screenshot is taken and the traces keep none (playwright.config.ts), so no picture of a camera is saved.

type Rect = { x: number; y: number; w: number; h: number; bottom: number; right: number };
type Measured = {
  inner: { w: number; h: number };
  /** The frame (`.sw-frame`, which clips what overflows it) and the screen's `main`: both must fill the window and no more. */
  frame: Rect;
  main: Rect;
  bar: Rect | null;
  /** The phone's bottom tab bar, when the window has one. */
  tabbar: Rect | null;
  area: Rect;
  /** The room the tiles are placed in: the area's client box less its padding (a reserved scrollbar gutter is not in it). */
  room: { w: number; h: number };
  tiles: Rect[];
  sheet: Rect | null;
  /** What scrolls in the sheet is `.body`, the rows' box: its content must fit it, so no row is cut off. */
  body: { rect: Rect; clientHeight: number; scrollHeight: number } | null;
  /** Every row's whole `<li>` box, the divider rows included. */
  rows: Rect[];
  /** The sheet's header row. */
  head: Rect | null;
};

const measure = (page: Page): Promise<Measured> => page.evaluate(() => {
  const rect = (element: Element | null) => {
    if (!element) return null;
    const r = element.getBoundingClientRect();
    return { x: r.x, y: r.y, w: r.width, h: r.height, bottom: r.bottom, right: r.right };
  };
  const sheet = document.querySelector('[data-overview]');
  const body = sheet?.querySelector('.body') ?? null;
  const area = document.querySelector('[data-grid-area]')!;
  const style = getComputedStyle(area);
  return {
    inner: { w: innerWidth, h: innerHeight },
    frame: rect(document.querySelector('.sw-frame'))!,
    main: rect(document.querySelector('main[data-screen]'))!,
    bar: rect(document.querySelector('header.topbar')),
    // Present in the page but not drawn (no height) unless the window is a phone upright.
    tabbar: (() => { const bar = rect(document.querySelector('nav.tabbar')); return bar && bar.h > 0 ? bar : null; })(),
    area: rect(area)!,
    room: {
      w: area.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight),
      h: area.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom),
    },
    tiles: [...document.querySelectorAll('a.tile')].map((tile) => rect(tile)!),
    sheet: rect(sheet),
    body: body ? { rect: rect(body)!, clientHeight: body.clientHeight, scrollHeight: body.scrollHeight } : null,
    rows: [...(sheet?.querySelectorAll('.names li') ?? [])].map((row) => rect(row)!),
    head: rect(sheet?.querySelector('.head') ?? null),
  };
});

/** The space round the tiles: none in Fill, but 2 px on a phone held upright, which has the tab bar. */
const margin = (m: Measured) => (m.tabbar ? 2 : 0);

/** What a sheet that fits looks like: all of it in the window, none of its rows cut off, the area ending where it starts. */
function expectSheetFits(m: Measured, where: string) {
  const sheet = m.sheet!;
  // The frame and the screen fill the window exactly: nothing hangs below it, where `.sw-frame` would clip it.
  expect(m.frame.bottom, where).toBeLessThanOrEqual(m.inner.h + 0.5);
  expect(m.main.bottom, where).toBeLessThanOrEqual(m.frame.bottom + 0.5);
  // The whole sheet is inside the window, above the phone's tab bar when there is one.
  expect(sheet.y, where).toBeGreaterThanOrEqual(m.main.y - 0.5);
  expect(sheet.bottom, where).toBeLessThanOrEqual((m.tabbar?.y ?? m.inner.h) + 0.5);
  expect(m.tabbar?.bottom ?? 0, where).toBeLessThanOrEqual(m.inner.h + 0.5);
  expect(sheet.right, where).toBeLessThanOrEqual(m.inner.w + 0.5);
  expect(m.head!.y, where).toBeGreaterThanOrEqual(sheet.y - 0.5);
  // The rows' box does not scroll (nothing is below its edge), and each row's whole box is inside it and the sheet.
  expect(m.body!.scrollHeight, where).toBeLessThanOrEqual(m.body!.clientHeight + 1);
  expect(m.rows.length, where).toBeGreaterThan(0);
  for (const row of m.rows) {
    expect(row.y, where).toBeGreaterThanOrEqual(Math.max(sheet.y, m.body!.rect.y) - 0.5);
    expect(row.bottom, where).toBeLessThanOrEqual(Math.min(sheet.bottom, m.body!.rect.bottom) + 0.5);
  }
  // The grid area runs from the top bar to the sheet, with nothing between.
  expect(Math.abs(m.area.y - m.bar!.bottom), where).toBeLessThanOrEqual(0.5);
  expect(Math.abs(m.area.bottom - sheet.y), where).toBeLessThanOrEqual(0.5);
}

const SIZES = [
  { width: 1280, height: 720 },
  { width: 1440, height: 900 },
  { width: 1920, height: 1080 },
  { width: 800, height: 1280 },
  { width: 600, height: 1400 },
];
/** A phone held upright: narrower than 600 px, so the grid has a bottom tab bar. */
const PHONE = { width: 390, height: 844 };

test.describe('the grid with the all-cameras timeline open fits the window', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264');
    admin = await fixture.sessionCookie();
  });
  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size: { width: number; height: number }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(1);
  }

  /** Waits for the sheet and its slide-up, then for the tiles to be placed for the area that is left. */
  async function openSheet(page: Page) {
    await page.keyboard.press('t');
    const sheet = page.locator('[data-overview]');
    await expect(sheet).toBeVisible();
    await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    // The tile's box follows the area it is in.
    await expect.poll(async () => {
      const m = await measure(page);
      return m.tiles.length === 1 && m.tiles[0].bottom <= m.area.bottom + 0.5;
    }).toBe(true);
  }

  for (const size of [...SIZES, PHONE]) {
    test(`one camera, ${size.width}×${size.height}: the picture is flush with the top of the area and the timeline is in the window`, async ({ context, page }) => {
      await open(context, page, size);
      // Closed, the picture is centred in the area (within 2 px: the offset is rounded down).
      await expect.poll(async () => {
        const c = await measure(page);
        return Math.abs((c.tiles[0].y - c.area.y) - (c.area.bottom - c.tiles[0].bottom)) <= 2;
      }, { message: `${size.width}×${size.height} closed: centred` }).toBe(true);
      const before = await measure(page);
      await openSheet(page);
      const m = await measure(page);
      const where = `${size.width}×${size.height}: ${JSON.stringify({ area: m.area, tile: m.tiles[0], sheet: m.sheet, before: before.tiles[0] })}`;
      expectSheetFits(m, where);
      // A phone's tab bar is under the sheet, and the sheet is not under it.
      expect(m.tabbar !== null, where).toBe(size.width < 600);

      // With the timeline open the grid sits against the top of the area: nothing is above the picture but the
      // grid's margin on a phone held upright, where any spare height is between it and the timeline, and it is as
      // large as the room allows: its width or its height fills the room (the area's client box less its padding), and
      // anywhere else both do.
      const tile = m.tiles[0];
      expect(Math.abs(tile.y - m.area.y - margin(m)), where).toBeLessThanOrEqual(0.5);
      if (!m.tabbar) expect(Math.max(m.room.w - tile.w, m.room.h - tile.h), where).toBeLessThanOrEqual(1);
      expect(tile.bottom, where).toBeLessThanOrEqual(m.area.bottom + 0.5);
      expect(Math.min(m.room.w - tile.w, m.room.h - tile.h), where).toBeLessThanOrEqual(1);
    });
  }

  test('the window resized with the timeline open places the picture again, and closing it gives the area back', async ({ context, page }) => {
    await open(context, page, SIZES[1]);
    await openSheet(page);
    for (const size of [SIZES[0], SIZES[3], SIZES[2], SIZES[1]]) {
      await page.setViewportSize(size);
      await expect.poll(async () => {
        const m = await measure(page);
        const tile = m.tiles[0];
        return {
          inWindow: m.sheet!.bottom <= m.inner.h + 0.5 && m.main.bottom <= m.inner.h + 0.5 && m.body!.scrollHeight <= m.body!.clientHeight + 1,
          meets: Math.abs(m.area.bottom - m.sheet!.y) <= 0.5 && Math.abs(m.area.y - m.bar!.bottom) <= 0.5,
          flush: Math.abs(tile.y - m.area.y - margin(m)) <= 0.5,
        };
      }, { message: `${size.width}×${size.height}` }).toEqual({ inWindow: true, meets: true, flush: true });
    }
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-overview]')).toHaveCount(0);
    await expect.poll(async () => {
      const m = await measure(page);
      // Closed, the grid is centred again, as before (within 2 px: the offset is rounded down).
      return Math.abs(m.area.bottom - (m.tabbar?.y ?? m.inner.h)) <= 0.5 && Math.abs((m.tiles[0].y - m.area.y) - (m.area.bottom - m.tiles[0].bottom)) <= 2;
    }).toBe(true);
  });
});

test.describe('the camera screen with its own timeline and events up fits the window', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // With analysis the events region mounts: the side column on a wide window, the list under the dock (or its drawer
    // handle) on a stacked one.
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });
  test.afterAll(async () => {
    await fixture?.close();
  });

  for (const size of [...SIZES, PHONE, { width: 844, height: 390 }]) {
    test(`${size.width}×${size.height}`, async ({ context, page }) => {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      await page.setViewportSize(size);
      await page.goto(`${fixture.origin}/camera/${fixture.cameras[0].id}?panel=1&events=1`);
      const screen = page.locator('[data-camera-screen]');
      await expect(page.locator('[data-camera-screen] .stage canvas.shown')).toBeVisible({ timeout: 30_000 });
      await expect(page.locator('[data-dock]')).toBeVisible();
      const layout = (await screen.getAttribute('data-layout'))!;
      // The events region is there in every layout but the floating one (a phone on its side).
      await expect(screen).toHaveAttribute('data-has-events', layout === 'floating' ? 'false' : 'true');
      const geometry = () => page.evaluate(() => {
        const rect = (selector: string) => {
          const r = document.querySelector(selector)!.getBoundingClientRect();
          return { x: r.x, y: r.y, bottom: r.bottom, right: r.right, w: r.width, h: r.height };
        };
        return {
          inner: { w: innerWidth, h: innerHeight },
          frame: rect('.sw-frame'), main: rect('main[data-screen]'), screen: rect('[data-camera-screen]'),
          stage: rect('[data-camera-screen] .stage'), canvas: rect('[data-camera-screen] .stage canvas.shown'),
          dock: rect('[data-dock]'), events: rect('[data-events]'),
        };
      });
      let g = await geometry();
      await expect.poll(async () => { g = await geometry(); return Math.round(g.dock.bottom); }, { message: 'settled' }).toBe(Math.round(g.dock.bottom));
      const where = `${size.width}×${size.height} ${layout}: ${JSON.stringify(g)}`;
      // The frame, the screen and the window agree: nothing hangs below the window, where `.sw-frame` would clip it.
      expect(Math.abs(g.frame.bottom - g.inner.h), where).toBeLessThanOrEqual(0.5);
      expect(Math.abs(g.main.bottom - g.inner.h), where).toBeLessThanOrEqual(0.5);
      expect(Math.abs(g.screen.y) + Math.abs(g.screen.bottom - g.inner.h), where).toBeLessThanOrEqual(1);
      // The picture is at the top: the stage starts at the window's top and the picture is drawn there (it covers the
      // stage's top edge, or is the whole picture letterboxed inside it), and it is not below the stage.
      expect(Math.abs(g.stage.y), where).toBeLessThanOrEqual(0.5);
      expect(g.canvas.y, where).toBeLessThanOrEqual(g.stage.y + g.stage.h / 2);
      expect(g.canvas.bottom, where).toBeGreaterThan(g.stage.y);
      // The dock is in the window, and in the layouts that stack it under the picture it starts where the picture ends.
      expect(g.dock.bottom, where).toBeLessThanOrEqual(g.inner.h + 0.5);
      expect(g.dock.right, where).toBeLessThanOrEqual(g.inner.w + 0.5);
      if (layout !== 'floating') {
        expect(g.dock.y, where).toBeGreaterThanOrEqual(g.stage.bottom - 0.5);
        expect(g.stage.bottom, where).toBeLessThanOrEqual(g.dock.y + 0.5);
      } else {
        expect(g.dock.y, where).toBeGreaterThan(g.stage.y);
      }
      // The events region is in the window: a column beside the picture and the dock, or under the dock.
      if (layout === 'side') {
        expect(g.events.x, where).toBeGreaterThanOrEqual(g.stage.right - 0.5);
        expect(g.events.right, where).toBeLessThanOrEqual(g.inner.w + 0.5);
        expect(g.events.y, where).toBeGreaterThanOrEqual(-0.5);
        expect(g.events.bottom, where).toBeLessThanOrEqual(g.inner.h + 0.5);
      } else if (layout === 'stacked') {
        expect(g.events.y, where).toBeGreaterThanOrEqual(g.dock.bottom - 0.5);
        expect(g.events.bottom, where).toBeLessThanOrEqual(g.inner.h + 0.5);
        expect(g.events.right, where).toBeLessThanOrEqual(g.inner.w + 0.5);
      }
    });
  }
});

test.describe('three cameras with the all-cameras timeline open and closed', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264');
    const silent = await fixture.silentEndpoint();
    for (const name of ['Camera 2', 'Camera 3']) await fixture.addCamera(name, silent, 'off');
    admin = await fixture.sessionCookie();
  });
  test.afterAll(async () => {
    await fixture?.close();
  });

  for (const size of [SIZES[0], SIZES[2], SIZES[3], PHONE]) {
    test(`${size.width}×${size.height}: every tile is inside the area, the area meets the timeline and the timeline is in the window`, async ({ context, page }) => {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      await page.setViewportSize(size);
      await page.goto(fixture.origin + '/');
      await expect(page.locator('a.tile')).toHaveCount(3);
      const closed = await measure(page);
      expect(Math.abs(closed.area.bottom - (closed.tabbar?.y ?? closed.inner.h)), 'closed: the area runs to the window\'s bottom (or the tab bar)').toBeLessThanOrEqual(0.5);
      await page.keyboard.press('t');
      const sheet = page.locator('[data-overview]');
      await expect(sheet).toBeVisible();
      await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      await expect.poll(async () => (await measure(page)).area.h).toBeLessThan(closed.area.h - 50);
      const open = await measure(page);
      const where = `${size.width}×${size.height}: ${JSON.stringify({ area: open.area, tiles: open.tiles, sheet: open.sheet })}`;
      expectSheetFits(open, where);
      expect(open.rows, where).toHaveLength(3);
      for (const tile of open.tiles) {
        expect(tile.y, where).toBeGreaterThanOrEqual(open.area.y - 0.5);
        expect(tile.bottom, where).toBeLessThanOrEqual(open.area.bottom + 0.5);
      }
      // The arrangement sits against the top of the area, and closed it is centred.
      expect(Math.abs(Math.min(...open.tiles.map((t) => t.y)) - open.area.y - margin(open)), where).toBeLessThanOrEqual(0.5);
      await page.keyboard.press('Escape');
      await expect(sheet).toHaveCount(0);
      await expect.poll(async () => {
        const c = await measure(page);
        const top = Math.min(...c.tiles.map((t) => t.y)) - c.area.y;
        const bottom = c.area.bottom - Math.max(...c.tiles.map((t) => t.bottom));
        return Math.abs(top - bottom) <= 2;
      }, { message: `${size.width}×${size.height} closed: centred` }).toBe(true);
    });
  }
});
