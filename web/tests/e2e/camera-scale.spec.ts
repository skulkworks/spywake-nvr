import { randomUUID } from 'node:crypto';
import { expect, test, type Browser, type BrowserContextOptions, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, Info } from '../../src/lib/sw/api';
import { buildTrackItems, type ClusterPill } from '../../src/ui/timeline/events';
import type { PointerKind } from '../../src/ui/timeline/sizes';
import { createTimelineView } from '../../src/ui/timeline/view';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A person's own scale on a camera's timeline, and the visits that go back to it ("Your scale"): an
// event that opens and a cluster that is clicked. Every rule and its cases are in camera-scale.test.ts; here are the
// ways a person meets them on the page, with real footage of simulated cameras and events the test answers itself.
//
// Nothing here opens, keeps or attaches a picture of a camera: every check is on numbers, words and places in the page.

const S = 1_000_000;
const MIN = 60 * S;
const HOUR = 60 * MIN;
const KEY = 'sw.timeline.span';

type Readout = {
  earliestUs: number | null; nowUs: number; live: boolean; inFlight: number; status: string;
  view: { spanUs: number; playheadUs: number; widthPx: number };
  drawn?: { spanUs: number; playheadUs: number };
  events: { trackEvents: number; selectedEventId: string | null };
};
type TestWindow = Window & { swCameraTimeline?: () => Readout; swCameraTimelineCounters?: { menusMade: number } };

const screen = (page: Page) => page.locator('[data-camera-screen]');
const label = (page: Page) => page.locator('[data-span-button]');
const track = (page: Page) => page.locator('[data-camera-dock] .sw-gestures');
const readout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;
const stored = (page: Page) => page.evaluate((key) => localStorage.getItem(key), KEY);
const span = async (page: Page) => (await readout(page))?.view.spanUs ?? 0;

let fixture: RecorderFixture;
let admin: Cookie;
let ids: string[];
const code: Record<string, number> = {};
let oldestUs = 0;

test.beforeAll(async () => {
  test.setTimeout(200_000);
  fixture = await RecorderFixture.start(2, 'mixed', false, false, false, { analysis: true });
  admin = await fixture.sessionCookie();
  ids = fixture.cameras.map((camera) => camera.id);
  for (const { name, code: number } of (await fixture.api<Info>('GET', '/info')).value.classes) code[name] = number;
  oldestUs = Date.now() * 1_000;
  await recorded(45);
});

test.afterAll(async () => {
  await fixture?.close();
});

/** Waits until there are `seconds` of footage. */
const recorded = (seconds: number) => new Promise((resolve) => setTimeout(resolve, Math.max(0, oldestUs / 1_000 + seconds * 1_000 - Date.now())));
/** An event of camera 1, `atS` seconds into the footage. */
const event = (atS: number, lengthS: number, name = 'car', kind: IncidentItem['kind'] = 'object'): IncidentItem => {
  const start = oldestUs + atS * S, end = start + lengthS * S;
  return {
    id: randomUUID(), camera_id: ids[0], kind, classes: kind === 'object' ? [code[name]] : [], start_us: start, end_us: end,
    activity_start_us: start, activity_end_us: end, track_ids: [], zone_ids: [], snapshot: null,
  };
};
/** Four cars, one pill at an hour. */
const cars = () => [10, 16, 22, 28].map((at) => event(at, 3));

/** A page of its own, with the server's events answered by `items`; `unlisted` are found by their ID alone. */
async function visitor(browser: Browser, items: readonly IncidentItem[], options: BrowserContextOptions = {}, own?: number, unlisted: readonly IncidentItem[] = []) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, ...options });
  await useLoopbackApp(context, fixture.origin);
  await context.addCookies([admin]);
  if (own !== undefined) await context.addInitScript(({ key, own }) => { if (localStorage.getItem(key) === null) localStorage.setItem(key, String(own)); }, { key: KEY, own });
  const errors: string[] = [];
  /** The ranges the events were asked for. */
  const asked: string[] = [];
  await context.route(/\/v0\/incidents(\/|\?|$)/, async (route) => {
    const url = new URL(route.request().url());
    const one = /\/v0\/incidents\/([^/]+)$/.exec(url.pathname)?.[1];
    if (one) {
      const item = [...items, ...unlisted].find((each) => each.id === one);
      return route.fulfill(item ? { json: item } : { status: 404, json: { error: { code: 'not_found', message: 'No such incident' } } });
    }
    asked.push(url.search);
    const from = Number(url.searchParams.get('start_us') ?? -Infinity), to = Number(url.searchParams.get('end_us') ?? Infinity);
    const cameras = url.searchParams.get('cameras');
    const newest = url.searchParams.get('order') !== 'asc';
    const found = items.filter((item) => item.end_us! > from && item.start_us < to && (!cameras || cameras.split(',').includes(item.camera_id)))
      .filter((item) => !url.pathname.includes('/cameras/') || url.pathname.includes(item.camera_id))
      .sort((a, b) => (newest ? b.start_us - a.start_us : a.start_us - b.start_us));
    return route.fulfill({ json: { items: found, next_cursor: null } });
  });
  const page = await context.newPage();
  page.setDefaultTimeout(15_000);
  page.on('pageerror', (error) => errors.push(error.message));
  return { context, page, asked, close: async () => { expect(errors).toEqual([]); await context.close(); } };
}

/** The camera with its timeline, paused at `atS` seconds into its footage (null: live), once it has its events. */
async function open(page: Page, atS: number | null, events: number, camera = 0, list = false) {
  const at = atS === null ? '' : `&t=${oldestUs + atS * S}`;
  await page.goto(`${fixture.origin}/camera/${ids[camera]}?panel=1${list ? '&events=1' : ''}${at}`);
  await expect(screen(page)).toHaveAttribute('data-timeline', atS === null ? 'live' : 'recorded', { timeout: 20_000 });
  if (atS !== null) await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 20_000 });
  await hasEvents(page, events);
}
const hasEvents = (page: Page, events: number) => expect.poll(async () => {
  const r = await readout(page);
  return r?.earliestUs != null && r.inFlight === 0 ? r.events.trackEvents : -1;
}, { timeout: 20_000 }).toBe(events);

/** The middle of the one pill `items` are drawn as. */
async function pill(page: Page, items: readonly IncidentItem[]) {
  const { view, nowUs } = await readout(page);
  const pointer = (await page.locator('[data-camera-dock] .sw-track').getAttribute('data-pointer')) as PointerKind;
  const drawn = buildTrackItems(items.map((item) => ({ id: item.id, startUs: item.start_us, endUs: item.end_us!, classes: ['vehicle'] })),
    createTimelineView({ model: 'fixed', ...view }), pointer, nowUs).items;
  expect(drawn.map((item) => item.type)).toEqual(['cluster']);
  const box = (await track(page).boundingBox())!;
  const { x1, x2 } = drawn[0] as ClusterPill;
  return { x: box.x + (x1 + x2) / 2, y: box.y + box.height / 2 };
}
/** The track has eased to where it goes. */
const atRest = (page: Page) => expect.poll(async () => {
  const { view, drawn = view } = await readout(page);
  return drawn.spanUs === view.spanUs && Math.abs(drawn.playheadUs - view.playheadUs) < S;
}).toBe(true);
/** Into the cluster, by a click on its pill. */
async function intoCluster(page: Page, items: readonly IncidentItem[], own = HOUR) {
  await expect.poll(() => span(page)).toBe(own);
  await atRest(page);
  await hasEvents(page, items.length);
  const at = await pill(page, items);
  await page.mouse.click(at.x, at.y);
  await expect.poll(() => span(page)).toBeLessThan(10 * MIN);
  await visits(page, own);
}
const words = (us: number) => (us === HOUR ? '1 h' : us === 4 * HOUR ? '4 h' : us === 5 * MIN ? '5 min' : '30 min');
/** On a visit: the label is the way back to the person's own scale, which it says. */
async function visits(page: Page, own = HOUR) {
  await expect(label(page)).toHaveText(words(own));
  await expect(label(page).locator('svg')).toBeVisible();
  await expect(label(page)).toHaveAccessibleName(`Back to your timeline zoom, ${words(own)}`);
  await expect(screen(page)).toHaveAttribute('data-visiting', 'true');
  await atRest(page);
}
/** Back at the person's own scale, with nothing written down but what they set themselves. */
async function isOwn(page: Page, own = HOUR, kept: string | null = null) {
  await expect.poll(() => span(page), { timeout: 15_000 }).toBe(own);
  await expect(label(page)).toHaveText(words(own));
  await expect(label(page).locator('svg')).toHaveCount(0);
  await expect(label(page)).toHaveAccessibleName(`Timeline zoom, ${words(own)}`);
  expect(await stored(page)).toBe(kept);
}
/** An hour's scale picked from the label's menu. */
async function pick(page: Page, us: number) {
  await label(page).click();
  await page.locator(`[data-span-option="${us}"]`).click();
  await expect.poll(() => span(page)).toBe(us);
}
const emptyClick = async (page: Page) => {
  const box = (await track(page).boundingBox())!;
  await page.mouse.click(box.x + box.width * 0.2, box.y + box.height / 2);
};
async function switchTo(page: Page, camera: number) {
  await page.locator('[data-switcher-button]').click();
  await page.locator(`[data-switcher-row="${ids[camera]}"]`).click();
  await expect(page).toHaveURL(new RegExp(ids[camera]));
}
const row = (page: Page, item: IncidentItem) => page.locator(`[data-event-row="${item.id}"]`);

test('a person’s scale is kept on this device, for every camera and every tab', async ({ browser }) => {
  const { context, page, close } = await visitor(browser, []);
  await open(page, null, 0);
  await isOwn(page);
  await pick(page, 4 * HOUR);
  await isOwn(page, 4 * HOUR, String(4 * HOUR));
  await page.reload();
  await isOwn(page, 4 * HOUR, String(4 * HOUR));
  // The other camera, without a new page, and one that a second tab opens.
  await switchTo(page, 1);
  await isOwn(page, 4 * HOUR, String(4 * HOUR));
  const second = await context.newPage();
  await open(second, null, 0);
  await isOwn(second, 4 * HOUR, String(4 * HOUR));
  // The buttons and the slider set it too, down to the smallest.
  await second.locator('[data-zoom-slider]').focus();
  await second.keyboard.press('End');
  await isOwn(second, 5 * MIN, String(5 * MIN));
  await open(page, null, 0, 1);
  await isOwn(page, 5 * MIN, String(5 * MIN));
  await close();
});

test('a click on a cluster is a visit: the label, Esc, an empty click and Go live go back, and moving about in it doesn’t', async ({ browser }) => {
  test.setTimeout(120_000);
  const items = cars();
  const { page, close } = await visitor(browser, items);
  await open(page, 40, items.length);
  await isOwn(page);

  // The label, which keeps the focus and has its menu again.
  await intoCluster(page, items);
  const at = (await readout(page)).view.playheadUs;
  await label(page).focus();
  await page.keyboard.press('Enter');
  await isOwn(page);
  expect(Math.abs((await readout(page)).view.playheadUs - at)).toBeLessThan(2 * S);
  await expect(label(page)).toBeFocused();
  await expect(page.locator('[data-dock-menu="span"]')).toHaveCount(0);
  await page.keyboard.press('Enter');
  await expect(page.locator('[data-dock-menu="span"]')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.locator('[data-dock-menu="span"]')).toHaveCount(0);

  // A jump and a drag stay in it. Esc leaves it, and only then closes the timeline.
  await intoCluster(page, items);
  const visit = await span(page);
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('ArrowRight');
  await expect.poll(async () => (await readout(page)).view.playheadUs - at).toBeGreaterThan(5 * S);
  const box = (await track(page).boundingBox())!;
  await page.mouse.move(box.x + box.width * 0.4, box.y + box.height / 2);

  await page.mouse.down();
  await page.mouse.move(box.x + box.width * 0.5, box.y + box.height / 2, { steps: 8 });
  await page.waitForTimeout(150);
  await page.mouse.up();
  await expect(screen(page)).toHaveAttribute('data-busy', 'false');
  expect(await span(page)).toBe(visit);
  await visits(page);
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('Escape');
  await isOwn(page);
  await expect(screen(page)).toHaveAttribute('data-panel', 'up');
  await page.keyboard.press('Escape');
  await expect(screen(page)).toHaveAttribute('data-panel', 'down');

  // A click beside the events goes where it was, at the own scale.
  await open(page, 40, items.length);
  await intoCluster(page, items);
  const before = (await readout(page)).view;
  await emptyClick(page);
  await isOwn(page);
  const after = await readout(page);
  expect(Math.abs(after.view.playheadUs - Math.max(before.playheadUs - 0.55 * before.spanUs, after.earliestUs!))).toBeLessThan(5 * S);

  // Go live.
  await intoCluster(page, items);
  await page.locator('[data-go-live]').click();
  await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
  await isOwn(page);
  await close();
});

test('an event that opens is a visit, over when it has played, on another pick and off the event', async ({ browser }) => {
  test.setTimeout(150_000);
  // Further apart than the list puts events in one row.
  const [first, second] = [event(8, 6, 'person'), event(76, 6)];
  await recorded(90);
  const { page, close } = await visitor(browser, [first, second], {}, 4 * HOUR);
  const own = String(4 * HOUR);
  await open(page, 40, 2, 0, true);
  await isOwn(page, 4 * HOUR, own);

  // It plays, and past its end the scale goes back while it plays on.
  await row(page, first).click();
  await expect.poll(() => span(page)).toBeLessThan(10 * MIN);
  await visits(page, 4 * HOUR);
  await isOwn(page, 4 * HOUR, own);
  expect((await readout(page)).view.playheadUs).toBeGreaterThanOrEqual(first.end_us! - S);
  expect((await readout(page)).view.playheadUs).toBeLessThan(first.end_us! + 8 * S);

  // Another event picked during it, from the list: that one's visit, and the same way back.
  await row(page, first).click();
  await visits(page, 4 * HOUR);
  await row(page, second).click();
  await expect.poll(async () => (await readout(page)).events.selectedEventId).toBe(second.id);
  await visits(page, 4 * HOUR);
  await label(page).click();
  await isOwn(page, 4 * HOUR, own);

  // A jump off it, a click beside it, Go live, and Esc, which closes the timeline as it does without a visit.
  await row(page, second).click();
  await visits(page, 4 * HOUR);
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('Shift+ArrowLeft');
  await isOwn(page, 4 * HOUR, own);
  await row(page, first).click();
  await visits(page, 4 * HOUR);
  await emptyClick(page);
  await isOwn(page, 4 * HOUR, own);
  await row(page, second).click();
  await visits(page, 4 * HOUR);
  await page.locator('[data-go-live]').click();
  await isOwn(page, 4 * HOUR, own);
  await row(page, second).click();
  await visits(page, 4 * HOUR);
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('Escape');
  await expect(screen(page)).toHaveAttribute('data-panel', 'down');
  await expect.poll(() => span(page)).toBe(4 * HOUR);
  await close();
});

test('a zoom by hand during a visit is the person’s scale from then on, and nothing goes back', async ({ browser }) => {
  test.setTimeout(120_000);
  const car = event(20, 6);
  const { page, close } = await visitor(browser, [car]);
  await open(page, 5, 1, 0, true);
  await row(page, car).click();
  await visits(page);
  // The scale of the visit itself, made the person's own.
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('+');
  await isOwn(page, 5 * MIN, String(5 * MIN));
  await expect.poll(async () => (await readout(page)).view.playheadUs, { timeout: 20_000 }).toBeGreaterThan(car.end_us! + S);
  await isOwn(page, 5 * MIN, String(5 * MIN));

  // With the wheel over the track, in a cluster.
  const items = cars();
  const other = await visitor(browser, items);
  await open(other.page, 40, items.length);
  await intoCluster(other.page, items);
  const visit = await span(other.page);
  const box = (await track(other.page).boundingBox())!;
  await other.page.mouse.move(box.x + box.width * 0.5, box.y + box.height / 2);
  await other.page.keyboard.down('Control');
  await other.page.mouse.wheel(0, 120);
  await other.page.keyboard.up('Control');
  await expect(screen(other.page)).toHaveAttribute('data-visiting', 'false');
  const set = await span(other.page);
  expect(set).toBeGreaterThan(visit);
  await expect.poll(() => stored(other.page)).toBe(String(set));
  await other.page.locator('main[data-screen]').focus();
  await other.page.keyboard.press('Escape');
  await expect(screen(other.page)).toHaveAttribute('data-panel', 'down');
  expect(await span(other.page)).toBe(set);
  await other.close();
  await close();
});

test('a reload, Back, a link to an event and another camera during a visit each leave the person’s own scale', async ({ browser }) => {
  test.setTimeout(150_000);
  const items = cars();
  const solo = event(15, 20, 'person');
  const { page, close } = await visitor(browser, items, {}, 4 * HOUR);
  const own = String(4 * HOUR);

  // Reload, in a cluster.
  await open(page, 40, items.length);
  await intoCluster(page, items, 4 * HOUR);
  await page.reload();
  await isOwn(page, 4 * HOUR, own);

  // Another camera, and the first again.
  await intoCluster(page, items, 4 * HOUR);
  await switchTo(page, 1);
  await isOwn(page, 4 * HOUR, own);
  await switchTo(page, 0);
  await isOwn(page, 4 * HOUR, own);

  // Back to the grid, and the camera again.
  await page.goto(`${fixture.origin}/`);
  await open(page, 40, items.length);
  await intoCluster(page, items, 4 * HOUR);
  await page.goBack();
  await expect(screen(page)).toHaveCount(0);
  await page.goForward();
  await isOwn(page, 4 * HOUR, own);
  await close();

  // A link to an event, on a device with a scale of its own: a visit, also after a reload, and none after Back.
  const linked = await visitor(browser, [solo], {}, 4 * HOUR);
  await linked.page.goto(`${fixture.origin}/`);
  await linked.page.goto(`${fixture.origin}/camera/${ids[0]}?ev=${solo.id}&panel=1`);
  await visits(linked.page, 4 * HOUR);
  expect(await span(linked.page)).toBeLessThan(10 * MIN);
  await linked.page.reload();
  await visits(linked.page, 4 * HOUR);
  expect(await stored(linked.page)).toBe(own);
  await label(linked.page).click();
  await isOwn(linked.page, 4 * HOUR, own);
  await linked.page.goBack();
  await open(linked.page, 8, 1);
  await isOwn(linked.page, 4 * HOUR, own);
  await linked.close();
});

test('in the Events player, Esc leaves a cluster before it leaves the player', async ({ browser }) => {
  const items = cars();
  const { page, close } = await visitor(browser, items);
  await page.goto(`${fixture.origin}/events`);
  await page.locator('[data-event-row]').first().click();
  await expect(screen(page)).toBeVisible({ timeout: 20_000 });
  await label(page).click();
  await intoCluster(page, items);
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('Escape');
  await isOwn(page);
  await expect(screen(page)).toBeVisible();
  await expect(page).toHaveURL(/\/events/);
  await close();
});

test('the timeline eases into a visit and back, asks the server nothing on the way, and with reduced motion is there at once', async ({ browser }) => {
  const items = cars();
  for (const reducedMotion of ['no-preference', 'reduce'] as const) {
    const { page, asked, close } = await visitor(browser, items, { reducedMotion });
    await open(page, 40, items.length);
    await expect.poll(() => span(page)).toBe(HOUR);
    const at = await pill(page, items);
    await page.waitForTimeout(500);
    await page.evaluate(() => {
      const spans: number[] = [];
      (window as unknown as { spans: number[] }).spans = spans;
      const look = () => {
        const r = (window as TestWindow).swCameraTimeline?.();
        const now = r?.drawn?.spanUs ?? r?.view.spanUs;
        if (now !== undefined && now !== spans.at(-1)) spans.push(now);
        requestAnimationFrame(look);
      };
      look();
    });
    asked.length = 0;
    await page.mouse.click(at.x, at.y);
    await visits(page);
    await page.waitForTimeout(700);
    await label(page).click();
    await isOwn(page);
    await page.waitForTimeout(700);
    const spans = await page.evaluate(() => (window as unknown as { spans: number[] }).spans);
    const visit = Math.min(...spans);
    if (reducedMotion === 'reduce') expect(spans).toEqual([HOUR, visit, HOUR]);
    else {
      // In, then out, every step on the way in one direction.
      const turn = spans.indexOf(visit);
      expect(turn).toBeGreaterThan(3);
      expect(spans.length - turn).toBeGreaterThan(4);
      expect(spans.slice(0, turn + 1)).toEqual(spans.slice(0, turn + 1).toSorted((a, b) => b - a));
      expect(spans.slice(turn)).toEqual(spans.slice(turn).toSorted((a, b) => a - b));
    }
    expect(asked.length).toBeLessThanOrEqual(2);
    await close();
  }
});

test('on a phone the way back is by the day, and a finger’s tap beside the events goes back too', async ({ browser }) => {
  const items = cars();
  const { page, close } = await visitor(browser, items, { viewport: { width: 390, height: 844 }, hasTouch: true });
  await open(page, 40, items.length);
  await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'true');
  const into = async () => {
    await expect.poll(async () => (await readout(page)).drawn?.spanUs).toBe(HOUR);
    await page.waitForTimeout(400);
    const at = await pill(page, items);
    await page.touchscreen.tap(at.x, at.y);
    await visits(page);
  };
  await into();
  await label(page).tap();
  await isOwn(page);
  await into();
  const box = (await track(page).boundingBox())!;
  await page.touchscreen.tap(box.x + box.width * 0.2, box.y + box.height / 2);
  await isOwn(page);
  await close();
});

test('a cluster’s card says what it holds in words, how many and what a click does, with the class’s icon', async ({ browser }) => {
  const items = cars();
  const { page, close } = await visitor(browser, items);
  await open(page, 40, items.length);
  const at = await pill(page, items);
  await page.mouse.move(at.x, at.y);
  const card = page.locator('[data-camera-dock] .sw-card');
  await expect(card).toHaveAttribute('data-state', 'cluster');
  await expect(card.locator('[data-part="label"]')).toHaveText('Vehicles');
  await expect(card.locator('[data-part="detail"]')).toHaveText('4 events · click to zoom');
  await expect(card.locator('[data-part="behind"] svg')).toHaveAttribute('data-cls', 'vehicle');
  // The icon is there, so nothing says that there is no picture.
  await expect(page.getByText('No picture here')).toHaveCount(0);
  await close();
});

/** The ⋯ menu's entries, as read, with what each says beside its words. */
async function entries(page: Page) {
  await page.locator('[data-more]').click();
  const menu = page.locator('[data-dock-menu="more"]');
  await expect(menu).toBeVisible();
  const texts = await menu.locator('[role^="menuitem"]').evaluateAll((all) => all.map((each) => {
    const hint = each.querySelector('.hint')?.textContent ?? '';
    return each.textContent!.trim().slice(0, hint ? -hint.length : undefined).trim() + (hint ? ` (${hint})` : '');
  }));
  // All of it is on screen, or a scroll away in it.
  const box = (await menu.boundingBox())!;
  const size = page.viewportSize()!;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.y).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(size.width);
  expect(box.y + box.height).toBeLessThanOrEqual(size.height);
  // One that is cut short ends partway down an entry, which shows that there is more.
  const cut = await menu.evaluate((el) => {
    if (el.scrollHeight <= el.clientHeight + 1) return null;
    const end = el.getBoundingClientRect().bottom;
    return [...el.querySelectorAll('[role^="menuitem"]')].map((each) => each.getBoundingClientRect()).some((r) => end > r.top + 12 && end < r.bottom - 12);
  });
  expect(cut).not.toBe(false);
  await menu.locator('[role^="menuitem"]').last().scrollIntoViewIfNeeded();
  await expect(menu.locator('[role^="menuitem"]').last()).toBeInViewport({ ratio: 0.9 });
  return texts;
}
const anyStream = /^Stream · (4K|HD|SD)$/;
const everywhere = ['Previous camera', 'Next camera', 'Camera settings', 'Copy camera settings link'];

test('the ⋯ menu has the app’s entries in its order, each where it does something', async ({ browser, browserName }) => {
  const { context, page, close } = await visitor(browser, []);
  if (browserName === 'chromium') await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await open(page, null, 0);
  await expect(page.locator('[data-stream-chip]').first()).toBeVisible({ timeout: 20_000 });
  const live = await entries(page);
  expect(live[0]).toMatch(anyStream);
  expect(live.slice(1)).toEqual(['Boxes (On)', ...everywhere, 'Performance figures (I)', 'Full screen (F)', 'Keyboard shortcuts (?)']);

  // The figures are a switch, as I is.
  const figures = page.locator('[data-more-performance]');
  await expect(figures).toHaveAttribute('role', 'menuitemcheckbox');
  await expect(figures).toHaveAttribute('aria-checked', 'false');
  await figures.click();
  await expect(page.locator('[data-more]')).toBeFocused();
  await entries(page);
  await expect(figures).toHaveAttribute('aria-checked', 'true');
  // A switch that is on is no place to begin.
  await expect(page.locator('[data-more-stream]')).toBeFocused();
  await figures.click();

  // Boxes opens its own menu in the window, over the button there is no room under, and gives the focus back.
  await entries(page);
  await page.locator('[data-more-boxes]').click();
  const boxes = page.locator('[data-boxes-menu]');
  await expect(boxes).toBeVisible();
  const box = (await boxes.boundingBox())!;
  expect(box.y).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(1440);
  expect(box.y + box.height).toBeLessThanOrEqual(900);
  await page.keyboard.press('Escape');
  await expect(boxes).toHaveCount(0);
  await expect(page.locator('[data-more]')).toBeFocused();

  // Stream opens the choice of streams, in the window.
  await entries(page);
  await page.locator('[data-more-stream]').click();
  const streams = page.locator('[data-stream-menu]');
  await expect(streams).toBeVisible();
  const at = (await streams.boundingBox())!;
  expect(at.y).toBeGreaterThanOrEqual(0);
  expect(at.x + at.width).toBeLessThanOrEqual(1440);
  expect(at.y + at.height).toBeLessThanOrEqual(900);
  await page.keyboard.press('Escape');
  await expect(streams).toHaveCount(0);
  await expect(screen(page)).toHaveAttribute('data-panel', 'up');

  if (browserName === 'chromium') {
    await entries(page);
    await page.locator('[data-more-copy-link]').click();
    await expect(page.locator('[data-dock-toast]')).toContainText('Camera settings link copied');
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(`${fixture.origin}/settings/cameras/${ids[0]}`);
  }

  // Away from live, paused: the frames, and no figures, which are the live picture's.
  await open(page, 20, 0);
  const paused = await entries(page);
  expect(paused[0]).toMatch(anyStream);
  expect(paused.slice(1)).toEqual(['Boxes (On)', 'Previous frame (,)', 'Next frame (.)', ...everywhere, 'Full screen (F)', 'Keyboard shortcuts (?)']);
  const picture = () => screen(page).getAttribute('data-picture-us').then(Number);
  const was = await picture();
  await page.locator('[data-more-next-frame]').click();
  await expect.poll(picture).toBeGreaterThan(was);
  expect(await picture()).toBeLessThan(was + S);

  // The next camera.
  await entries(page);
  await page.locator('[data-more-next-camera]').click();
  await expect(page).toHaveURL(new RegExp(ids[1]));
  await close();
});

test('on a phone the ⋯ menu has the app’s entries, held upright, small and sideways, where it also goes back', async ({ browser }) => {
  for (const [width, height] of [[390, 844], [320, 568], [844, 390], [568, 320]]) {
    const { page, close } = await visitor(browser, [], { viewport: { width, height }, hasTouch: true });
    await page.goto(`${fixture.origin}/`);
    await open(page, null, 0);
    // What the picture is comes with it.
    await expect.poll(async () => {
      const words = await entries(page);
      await page.keyboard.press('Escape');
      return anyStream.test(words[0]);
    }, { timeout: 20_000 }).toBe(true);
    const found = await entries(page);
    const full = await page.evaluate(() => document.fullscreenEnabled);
    expect(found.slice(1), `${width}×${height}`).toEqual(['Boxes (On)', ...everywhere, 'Performance figures (I)',
      ...(full ? ['Full screen (F)'] : []), ...(width > height ? ['Back'] : []), 'Keyboard shortcuts (?)']);
    if (width > height) {
      await page.locator('[data-more-back]').click();
      await expect(screen(page)).toHaveCount(0);
    }
    await close();
  }
});

/** What Safari sends for a trackpad's pinch, which no test can make; `null` takes it away, as the window losing the focus does. */
const pinch = (page: Page, scales: readonly (number | null)[]) => track(page).evaluate((el, scales) => {
  const send = (type: string, scale: number) => el.dispatchEvent(Object.defineProperty(new Event(type, { bubbles: true, cancelable: true }), 'scale', { value: scale }));
  send('gesturestart', 1);
  for (const scale of scales) if (scale === null) window.dispatchEvent(new Event('blur')); else send('gesturechange', scale);
  if (scales.at(-1) !== null) send('gestureend', 1);
}, scales);

test('a pinch in a cluster sets the person’s scale once it ends, also back where it began; one taken away sets nothing', async ({ browser }) => {
  const items = cars();
  const { page, close } = await visitor(browser, items);
  await open(page, 40, items.length);
  await page.evaluate(() => {
    const written: string[] = [];
    (window as unknown as { written: string[] }).written = written;
    const set = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key: string, value: string) { if (key === 'sw.timeline.span') written.push(value); set.call(this, key, value); };
  });
  const written = () => page.evaluate(() => (window as unknown as { written: string[] }).written);
  await intoCluster(page, items);
  const visit = await span(page);
  await pinch(page, [0.8, 0.5, null]);
  await atRest(page);
  await visits(page);
  expect(await span(page)).toBe(visit);
  expect(await written()).toEqual([]);

  await pinch(page, [0.8, 0.5, 0.8, 1]);
  await expect(label(page).locator('svg')).toHaveCount(0);
  expect(await span(page)).toBe(visit);
  expect(await written()).toEqual([String(visit)]);
  await page.locator('main[data-screen]').focus();
  await page.keyboard.press('Escape');
  await expect(screen(page)).toHaveAttribute('data-panel', 'down');
  expect(await span(page)).toBe(visit);
  await close();
});

test('on a phone held sideways the focus goes with the way back: to it as a visit begins, to the zoom as it ends', async ({ browser }) => {
  const car = event(20, 20);
  for (const [width, height] of [[568, 320], [812, 375]]) {
    const { page, close } = await visitor(browser, [car], { viewport: { width, height }, hasTouch: true });
    await open(page, 42, 1);
    await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'overlay');
    if (width < 700) {
      await page.locator('[data-zoom-out]').focus();
      await page.keyboard.press('[');
    } else {
      // The slider keeps its own keys: the event is one the page opens while it has the focus.
      await page.locator('[data-zoom-slider]').focus();
      await page.evaluate((id) => { history.pushState(null, '', `${location.pathname}?panel=1&ev=${id}`); window.dispatchEvent(new PopStateEvent('popstate')); }, car.id);
    }
    await visits(page);
    await expect(label(page)).toBeFocused();
    await page.keyboard.press('Enter');
    await expect.poll(() => span(page)).toBe(HOUR);
    await expect(page.locator('[data-zoom-slider]')).toBeFocused();
    await close();
  }
});

test('in the Events player the ⋯ menu has no Full screen, and Esc on the zoom slider leaves the event’s visit alone, and a cluster', async ({ browser }) => {
  const long = event(5, 30);
  const { page, close } = await visitor(browser, [long]);
  await page.goto(`${fixture.origin}/events`);
  await row(page, long).click();
  await visits(page);
  const words = await entries(page);
  expect(words.filter((each) => each.startsWith('Full screen'))).toEqual([]);
  await page.keyboard.press('Escape');
  await page.locator('[data-zoom-slider]').focus();
  await page.keyboard.press('Escape');
  await page.waitForTimeout(300);
  await visits(page);
  await close();

  const items = cars();
  const other = await visitor(browser, items);
  await other.page.goto(`${fixture.origin}/events`);
  await other.page.locator('[data-event-row]').first().click();
  await visits(other.page);
  await label(other.page).click();
  await intoCluster(other.page, items);
  await other.page.locator('[data-zoom-slider]').focus();
  await other.page.keyboard.press('Escape');
  await isOwn(other.page);
  await expect(screen(other.page)).toBeVisible();
  await other.close();
});

test('an object left behind is about the minute it was left, also when no list holds it and it has no region', async ({ browser }) => {
  const left = event(10, 5 * 3600, 'car', 'left_object');
  const { page, close } = await visitor(browser, [], {}, 4 * HOUR, [left]);
  await page.goto(`${fixture.origin}/camera/${ids[0]}?ev=${left.id}&panel=1`);
  await visits(page, 4 * HOUR);
  expect(await span(page)).toBeLessThan(10 * MIN);
  await close();
});

test('Back within a camera lets its event go: live again, or at the time the address had', async ({ browser }) => {
  const car = event(20, 20);
  const { page, close } = await visitor(browser, [car]);
  for (const at of [null, 40]) {
    await open(page, at, 1);
    await page.evaluate((id) => { history.pushState(null, '', `${location.pathname}?panel=1&ev=${id}`); window.dispatchEvent(new PopStateEvent('popstate')); }, car.id);
    await expect.poll(async () => (await readout(page)).events.selectedEventId).toBe(car.id);
    await visits(page);
    await page.goBack();
    await expect.poll(async () => (await readout(page)).events.selectedEventId).toBeNull();
    await expect(screen(page)).toHaveAttribute('data-timeline', at === null ? 'live' : 'recorded');
    await isOwn(page);
    if (at !== null) await expect.poll(async () => Math.abs((await readout(page)).view.playheadUs - oldestUs - at * S)).toBeLessThan(2 * S);
    await expect(page).not.toHaveURL(/[?&]ev=/);
    // Forward opens it again.
    await page.goForward();
    await expect.poll(async () => (await readout(page)).events.selectedEventId).toBe(car.id);
    await visits(page);
  }
  await close();
});

test('an event still going on that neither the list nor the timeline holds is over when it ends', async ({ browser }) => {
  const motion: IncidentItem = { ...event(38, 3, 'car', 'motion'), end_us: null };
  const { context, page, close } = await visitor(browser, []);
  let cursor: { generation: string; revision: number } | null = null;
  let send: ((message: string) => void) | null = null;
  await context.route('**/v0/snapshot*', async (route) => {
    const response = await route.fetch();
    const { generation, revision } = await response.json() as { generation: string; revision: number };
    cursor = { generation, revision };
    await route.fulfill({ response });
  });
  await context.routeWebSocket(/\/v0\/events/, (ws) => {
    ws.connectToServer().onMessage((message) => {
      // The server's own changes wait outside: the page gets this test's, numbered after its snapshot.
      if (typeof message === 'string' && (JSON.parse(message) as { type: string }).type === 'transaction') return;
      ws.send(message);
    });
    send = (message) => ws.send(message);
  });
  let now = motion;
  await context.route(`**/v0/incidents/${motion.id}`, (route) => route.fulfill({ json: now }));
  const change = (one: object) => {
    const previous = cursor!.revision++;
    send!(JSON.stringify({ type: 'transaction', generation: cursor!.generation, previous, revision: previous + 1, changes: [one] }));
  };
  const viewing = await fixture.api<{ value: Record<string, unknown> }>('GET', '/viewing');
  await fixture.api('PUT', '/viewing', { ...viewing.value.value, plain_motion: 'hidden' }, { 'If-Match': viewing.etag ?? '' });
  try {
    await page.goto(`${fixture.origin}/camera/${ids[0]}?ev=${motion.id}&panel=1`);
    await visits(page);
    const { id, ...data } = motion;
    change({ op: 'upsert', entry: { id, version: 1, resource: { kind: 'incident', data } } });
    await page.waitForTimeout(500);
    await visits(page);
    now = { ...motion, end_us: motion.start_us + 3 * S };
    change({ op: 'remove', kind: 'incident', id });
    await isOwn(page);
    expect((await readout(page)).events.trackEvents).toBe(0);
  } finally {
    const last = await fixture.api<{ value: Record<string, unknown> }>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', viewing.value.value, { 'If-Match': last.etag ?? '' });
  }
  await close();
});

test('the ⋯ menu’s entries are made when they change, not as the clock ticks', async ({ browser }) => {
  const { page, close } = await visitor(browser, [], {}, 5 * MIN);
  await open(page, null, 0);
  await expect(page.locator('[data-stream-chip]').first()).toBeVisible({ timeout: 20_000 });
  const made = () => page.evaluate(() => (window as TestWindow).swCameraTimelineCounters!.menusMade);
  await entries(page);
  const before = await made();
  expect(before).toBeGreaterThan(0);
  const was = (await readout(page)).view.playheadUs;
  await page.waitForTimeout(2_000);
  expect((await readout(page)).view.playheadUs).toBeGreaterThan(was);
  expect(await made() - before).toBeLessThanOrEqual(2);
  await close();
});
