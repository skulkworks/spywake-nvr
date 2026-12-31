import { join } from 'node:path';
import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera, Item_for_Viewing, Point } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Search an area under a real pointer: the outline drawn on a camera's
// picture, on it when zoomed, the events that reached it, Other movement under them, and its way into the zone editor.
// The rules and the geometry are in tests/area-search.test.ts. Pictures of it are taken only with SW_AREA_SHOTS=<folder>.

const S = 1_000_000;
const MINUTE = 60 * S;
type TestWindow = Window & {
  swCameraZoom?: () => { level: number; x: number; y: number; box: { left: number; top: number; width: number; height: number } | null };
};
const SHOTS = process.env.SW_AREA_SHOTS;

test.describe('Search an area', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  let item: IncidentItem;
  /** The start of a stretch of movement in no event, in the upper left of the picture. */
  let stirred: number;
  /** Plain motion four days ago in the middle of the picture's height, with footage: its start and its ID. */
  let before: { startUs: number; id: string };

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
    const { main, sub } = current.value.value.settings;
    await fixture.api('PUT', `/cameras/${id}`, {
      ...current.value.value,
      settings: { main: [...main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'), { key: 'pre_roll_us', value: 2 * S }, { key: 'post_roll_us', value: 3 * S }], sub },
    }, { 'If-Match': current.etag ?? '' });
    // A person walks from the left of the picture to its right, in the middle of its height.
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us + 4 * S;
    await fixture.scriptAnalysis([{ from_us: at, to_us: at + 6 * S, from: [0.05, 0.35, 0.14, 0.3], to: [0.75, 0.35, 0.14, 0.3] }]);
    await expect.poll(async () => {
      item = (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object&limit=5`)).value.items[0];
      return item?.end_us != null;
    }, { timeout: 60_000, message: 'a closed event' }).toBe(true);
    await fixture.scriptAnalysis([]);
    stirred = Math.floor((item.start_us - 3 * MINUTE) / MINUTE) * MINUTE + 10 * S;
    fixture.seedMovement(stirred, 4);
    const startUs = item.start_us - 4 * 1440 * MINUTE;
    before = { startUs, id: fixture.seedMotion(item.id, startUs) };
    await fixture.seedFootage(startUs - MINUTE, startUs + MINUTE);
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(page: Page, width: number, height: number) {
    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    await page.setViewportSize({ width, height });
    await page.goto(`${fixture.origin}/camera/${id}`);
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-timeline', 'live', { timeout: 20_000 });
    await expect(page.locator('[data-live-canvas].shown')).toBeVisible({ timeout: 15_000 });
  }

  const outline = (page: Page) => page.locator('[data-area-outline]');
  const row = (page: Page) => page.locator(`[data-event-row="${item.id}"]`);

  /** The whole picture's box and its zoom. The canvas itself has only what the screen shows of it in Fill. */
  const zoom = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraZoom!());

  /** A point of the picture on the page, whatever its fit and zoom. */
  async function spot(page: Page, x: number, y: number) {
    const { box, level, x: left, y: top } = await zoom(page);
    return [box!.left + (x - left) * level * box!.width, box!.top + (y - top) * level * box!.height] as const;
  }

  async function drag(page: Page, from: readonly [number, number], to: readonly [number, number]) {
    await page.mouse.move(...await spot(page, ...from));
    await page.mouse.down();
    await page.mouse.move(...await spot(page, (from[0] + to[0]) / 2, (from[1] + to[1]) / 2));
    await page.mouse.move(...await spot(page, ...to));
    await page.mouse.up();
  }

  async function points(page: Page): Promise<Point[]> {
    const text = (await outline(page).getAttribute('data-points')) ?? '';
    return text.split(' ').map((pair) => { const [x, y] = pair.split(',').map(Number); return { x, y }; });
  }

  async function expectPoints(page: Page, wanted: readonly (readonly [number, number])[]) {
    await expect.poll(async () => {
      const now = await points(page);
      return now.length === wanted.length && now.every((p, i) => Math.abs(p.x - wanted[i][0]) < 0.01 && Math.abs(p.y - wanted[i][1]) < 0.01);
    }, { message: `the outline at ${JSON.stringify(wanted)}` }).toBe(true);
  }

  async function plainMotion(setting: 'listed' | 'faint') {
    const viewing = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...viewing.value.value, plain_motion: setting }, { 'If-Match': viewing.etag ?? '' });
  }

  /** The drawn corner is on its point of the picture on the page. */
  async function expectOnPicture(page: Page, index: number) {
    const box = (await page.locator(`[data-area-corner="${index}"]`).boundingBox())!;
    const p = (await points(page))[index];
    const [x, y] = await spot(page, p.x, p.y);
    expect(Math.abs(box.x + box.width / 2 - x)).toBeLessThan(1.5);
    expect(Math.abs(box.y + box.height / 2 - y)).toBeLessThan(1.5);
  }

  const shot = async (page: Page, name: string) => { 
    if (!SHOTS) return;
    await page.waitForTimeout(500);
    await page.screenshot({ path: join(SHOTS, `${name}.png`) });
  };

  test('draws an outline with the mouse, lists what reached it, and Esc gives everything back', async ({ page }) => {
    await open(page, 1440, 900);
    const button = page.locator('[data-area-button]');
    await page.mouse.move(700, 400);
    await button.click();
    await expect(button).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-area-hint]')).toHaveText('Drag over the part of the picture to search.');
    // A click isn't an outline.
    await page.mouse.click(...await spot(page, 0.5, 0.5));
    await expect(page.locator('[data-area-hint]')).toBeVisible();
    await expect(outline(page)).toHaveCount(0);
    await shot(page, 'web-desktop-1-ready');

    // The right of the picture, which the person reaches some seconds into the event.
    await drag(page, [0.6, 0.3], [0.8, 0.7]);
    await expectPoints(page, [[0.6, 0.3], [0.8, 0.3], [0.8, 0.7], [0.6, 0.7]]);
    await expect(page.locator('[data-area-chip]')).toBeVisible();
    await expect(row(page)).toBeVisible();
    // Another outline is another list: it starts at its top.
    const list = page.locator('[data-events-list] [data-events-scroll]');
    await list.evaluate((element) => { element.style.maxHeight = '60px'; element.scrollTop = 30; });
    await expect.poll(() => list.evaluate((element) => element.scrollTop)).toBe(30);
    await drag(page, [0.8, 0.3], [0.88, 0.2]);
    await expect.poll(() => list.evaluate((element) => element.scrollTop)).toBe(0);
    await list.evaluate((element) => { element.style.maxHeight = ''; });
    await expectPoints(page, [[0.6, 0.3], [0.88, 0.2], [0.8, 0.7], [0.6, 0.7]]);
    await expectOnPicture(page, 1);
    await expect(row(page)).toBeVisible();
    await shot(page, 'web-desktop-2-results');

    // Zoomed with the wheel, the outline stays on its part of the picture.
    await page.mouse.move(...await spot(page, 0.7, 0.5));
    await page.keyboard.down('Control');
    await page.mouse.wheel(0, -150);
    await page.keyboard.up('Control');
    await expect.poll(async () => (await zoom(page)).level).toBeGreaterThan(1.2);
    await page.waitForTimeout(400);
    await expectOnPicture(page, 0);
    await page.keyboard.press('0');

    // Where the usual list shows plain motion, so does this one, on any day, and an event of another day opens like any.
    const days = page.locator('[data-day-section]'), movement = page.locator('[data-other-movement]');
    const older = page.locator(`[data-event-row="${before.id}"]`);
    await expect(days).toHaveText([/Today\s*1 event/]);
    await plainMotion('listed');
    await expect(days).toHaveCount(2);
    await expect(movement).toHaveCount(2);
    await expect(page.locator('[data-events-end]')).toHaveText('That’s everything from the last 30 days');
    await older.click();
    const playhead = async () => Number(await page.locator('[data-camera-screen]').getAttribute('data-playhead-us'));
    await expect.poll(async () => Math.abs(await playhead() - before.startUs)).toBeLessThan(MINUTE);
    await expect(outline(page)).toHaveCount(1);
    await expect(row(page)).toBeVisible();
    await shot(page, 'web-desktop-4-another-day');
    // Else it is no row. Its day stands there only while the playhead is in it, with the motion in its Other movement, though
    // the server records movement since today only.
    await plainMotion('faint');
    await expect(older).toHaveCount(0);
    await expect(days).toHaveText([/Today\s*1 event/, /\w\s*No events/]);
    await movement.last().locator('[data-other-movement-toggle]').click();
    await expect(movement.last().locator('[data-recorded-since]')).toHaveText('Only motion events');
    await movement.last().locator('[data-movement]').click();
    await expect.poll(async () => Math.abs(await playhead() - before.startUs)).toBeLessThan(MINUTE);
    await expect(outline(page)).toHaveCount(1);
    await shot(page, 'web-desktop-5-plain-motion');

    // It opens as the person comes in, not where the event starts.
    await row(page).click();
    const screen = page.locator('[data-camera-screen]');
    await expect.poll(async () => Number(await screen.getAttribute('data-playhead-us')) - item.start_us, { timeout: 15_000 }).toBeGreaterThan(2 * S);
    await expect(outline(page)).toHaveCount(1);

    await page.keyboard.press('Escape');
    await expect(outline(page)).toHaveCount(0);
    await expect(page.locator('[data-area-chip]')).toHaveCount(0);
    await expect(button).toHaveAttribute('aria-pressed', 'false');
    await expect(screen).toBeVisible();
  });

  test('an area nothing reached says so, lists its other movement when asked, and opens as a new zone', async ({ page }) => {
    const asked: string[] = [];
    page.on('request', (request) => { if (request.url().includes('/v0/movement')) asked.push(request.url()); });
    await open(page, 1440, 900);
    await page.mouse.move(700, 400);
    await page.locator('[data-area-button]').click();
    await drag(page, [0.3, 0.05], [0.6, 0.22]);
    await expect(page.locator('[data-events-list]')).toContainText('No events in this area in the last 30 days.');
    await expect(page.locator('[data-day-section]')).toHaveText(/^\s*Today\s*No events\s*$/);
    await expect(row(page)).toHaveCount(0);
    expect(asked).toEqual([]);
    await page.locator('[data-other-movement-toggle]').click();
    await expect(page.locator(`[data-movement="${stirred}"]`)).toBeVisible();
    await expect(page.locator(`[data-movement="${stirred}"]`)).toContainText('4s');
    await expect(page.locator('[data-recorded-since]')).toContainText('Only motion events before');
    await shot(page, 'web-desktop-3-other-movement');

    await page.locator('[data-area-save-zone]').click();
    const editor = page.locator('[data-settings-dialog="area-editor"]');
    await expect(editor).toBeVisible({ timeout: 15_000 });
    await expect(editor.locator('[data-area-name]')).toHaveValue('');
    await expect.poll(async () => (await editor.locator('[data-outline-canvas]').getAttribute('data-points'))?.split(' ').length).toBe(4);
    expect(new URL(page.url()).search).toBe('');
    expect((await fixture.api<{ items: unknown[] }>('GET', `/zones?camera=${id}`)).value.items).toEqual([]);
  });

  test('on an upright phone it starts in the menu', async ({ browser }) => {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true, deviceScaleFactor: 2 });
    try {
      const page = await context.newPage();
      await open(page, 390, 844);
      await expect(page.locator('[data-area-button]')).toHaveCount(0);
      await page.locator('[data-more]').click();
      await page.locator('[data-more-search-area]').click();
      await expect(page.locator('[data-area-hint]')).toBeVisible();
      await shot(page, 'web-phone-1-ready');
      await drag(page, [0.6, 0.3], [0.8, 0.7]);
      await expect(row(page)).toBeVisible();
      await expect(page.locator('[data-area-chip]')).toBeInViewport();
      await shot(page, 'web-phone-2-results');
      await page.locator('[data-other-movement-toggle]').click();
      await expect(page.locator('[data-other-movement-count]')).toBeVisible();
      await shot(page, 'web-phone-3-other-movement');
    } finally {
      await context.close();
    }
  });
});
