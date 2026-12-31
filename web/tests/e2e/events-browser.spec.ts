import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Locator, type Page, type WebSocket } from '@playwright/test';
import type { ActivityDays, IncidentItem, IncidentPage, Info, Item_for_Camera, Item_for_Viewing, Viewing } from '../../src/lib/sw/api';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The events browser at /events and the row thumbnails, against a loopback fixture server with
// two simulated cameras and scripted detections. Every context goes through useLoopbackApp before its first page, and
// every browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here
// saves, opens or attaches any screenshot, video or picture: assertions read the address, DOM state, attributes, the
// page's readouts (`swEventsBrowser`, `swCameraTimeline`, `swThumbs`, registered with the page's diagnostics switch
// on) and the requests the page sends. Thumbnails are checked by the requests for them, the cache's counters, the
// size of the canvas they are drawn on and calls to ImageBitmap.close, never by looking at them.

const S = 1_000_000;
/** One frame interval of the fixture's 20 fps main stream. */
const MAIN_FRAME_US = 50_000;

type BrowserReadout = { rows: number; loading: boolean; complete: boolean; total: number | null; selectedId: string | null; pick: number };
type CameraReadout = {
  playback: { kind: string; pictureUs: number | null };
  events: { selectedEventId: string | null; trackEvents: number };
};
type TestWindow = Window & {
  swEventsBrowser?: () => BrowserReadout;
  swCameraTimeline?: () => CameraReadout;
  swCameraProbe?: (lane: 'live' | 'recorded') => Promise<BoxProbe | null>;
  swThumbs?: () => { requested: readonly string[]; hits: number };
  swDiagnostics?: boolean;
  __cspViolations?: string[];
  __closedBitmaps?: number;
};

const browserReadout = (page: Page) => page.evaluate(() => (window as TestWindow).swEventsBrowser?.() ?? null);
const cameraReadout = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null);
const thumbStats = (page: Page) => page.evaluate(() => (window as TestWindow).swThumbs?.() ?? null);
const rows = (page: Page) => page.locator('[data-events-browser] [data-event-row]');
const rowIds = (page: Page) => rows(page).evaluateAll((els) => els.map((e) => e.getAttribute('data-event-row')));
const query = (page: Page) => new URL(page.url()).searchParams;

/**
 * WebKit's own console error when the page closes a WebSocket that has not opened yet: the app does so on purpose when
 * the last view of a lane goes before its socket opens. A test either waits until no socket is still connecting
 * before it moves on (`settle`), or, where the change is the point of the test, allows it during that change only
 * (`teardown`).
 */
const SOCKET_CLOSED_EARLY = /WebSocket is closed before the connection is established/;

type Policy = ((where: string) => Promise<void>) & {
  /** Waits until every media WebSocket the page has opened is open (a frame sent or received) or closed. */
  settle(): Promise<void>;
  /**
   * An intended teardown: `run` changes the view while its sockets may still be connecting. WebKit's early-close
   * error is allowed while it runs and until `stays` (the camera screen that remains, when one does) shows a picture
   * and every socket has settled; not before, not after.
   */
  teardown(run: () => Promise<void>, stays?: Locator): Promise<void>;
};

/**
 * Collects content-policy violations, page errors and console errors (but those matching `allowed`: a request the
 * test makes fail on purpose), and turns the page's diagnostics switch on before it loads, so the screens register
 * the readouts the tests read. Without `diagnostics` the page is an ordinary one. Follows the page's WebSockets for
 * `settle` and `teardown`.
 */
async function watch(page: Page, allowed: readonly RegExp[] = [], diagnostics = true): Promise<Policy> {
  const errors: string[] = [];
  let tearingDown = false;
  page.on('console', (message) => {
    if (message.type() !== 'error' || allowed.some((pattern) => pattern.test(message.text()))) return;
    if (tearingDown && SOCKET_CLOSED_EARLY.test(message.text())) return;
    errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  const connecting = new Set<WebSocket>();
  // Media sockets only: the session's event socket lives as long as the sign-in, may be quiet, and no view closes it.
  page.on('websocket', (socket) => {
    if (!new URL(socket.url()).pathname.startsWith('/v0/media')) return;
    connecting.add(socket);
    const settled = () => { connecting.delete(socket); };
    socket.on('framereceived', settled);
    socket.on('framesent', settled);
    socket.on('close', settled);
    socket.on('socketerror', settled);
  });
  if (diagnostics) await page.addInitScript(() => { (window as TestWindow).swDiagnostics = true; });
  await page.addInitScript(() => {
    const w = window as TestWindow;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const settle = async () => {
    await expect.poll(() => [...connecting].map((socket) => socket.url().replace(/[?].*/, '')), { timeout: 20_000, message: 'a WebSocket was still connecting' }).toEqual([]);
  };
  const check = async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
  return Object.assign(check, {
    settle,
    async teardown(run: () => Promise<void>, stays?: Locator) {
      tearingDown = true;
      try {
        await run();
        if (stays) await expect(stays).not.toHaveAttribute('data-picture-us', '', { timeout: 20_000 });
        await settle();
      } finally {
        tearingDown = false;
      }
    },
  });
}

function walk(fromUs: number, toUs: number) {
  return {
    from_us: fromUs,
    to_us: toUs,
    from: [0.15, 0.35, 0.14, 0.3] as [number, number, number, number],
    to: [0.7, 0.35, 0.14, 0.3] as [number, number, number, number],
  };
}

/** Waits until `screen` (a camera screen, embedded or not) shows a picture of `item`: the event is selected and its recording's socket is open. */
async function showsEvent(screen: Locator, item: IncidentItem) {
  await expect.poll(async () => {
    const picture = Number(await screen.getAttribute('data-picture-us'));
    return (await screen.getAttribute('data-selected-event')) === item.id && Number.isFinite(picture) && picture >= item.start_us - MAIN_FRAME_US;
  }, { timeout: 20_000, message: `the camera did not show event ${item.id}` }).toBe(true);
}

async function closedIncidents(fixture: RecorderFixture, cameraId?: string): Promise<IncidentItem[]> {
  const cams = cameraId ? `cameras=${cameraId}&` : '';
  const res = await fixture.api<IncidentPage>('GET', `/incidents?${cams}kinds=object&order=desc&limit=100`);
  return res.value.items.filter((item) => item.end_us != null);
}

/** Ends this page's session at the server (its device is removed) and waits for the signed-out sheet. */
async function endSession(page: Page, fixture: RecorderFixture) {
  const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
  await fixture.api('DELETE', '/devices/' + principal);
  const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
  await expect(sheet).toBeVisible({ timeout: 10_000 });
  return sheet;
}

/**
 * Holds the mirror's first snapshot (`GET /v0/snapshot`, where the catalog comes from) while `hold()` is on, and lets the
 * held requests go on `release()`: the page's other reads (`/info`, `/session`, the incident requests) answer, and the
 * catalog does not arrive.
 */
async function holdableMirror(page: Page) {
  let held = false;
  const waiting: (() => void)[] = [];
  await page.route('**/v0/snapshot?*', async (route) => {
    if (held) await new Promise<void>((go) => waiting.push(go));
    await route.fallback();
  });
  return {
    hold() { held = true; },
    release() {
      held = false;
      for (const go of waiting.splice(0)) go();
    },
  };
}

/** Counts ImageBitmap.close calls on the page from its load. */
async function countClosedBitmaps(page: Page) {
  await page.addInitScript(() => {
    const w = window as TestWindow;
    w.__closedBitmaps = 0;
    const close = ImageBitmap.prototype.close;
    ImageBitmap.prototype.close = function (this: ImageBitmap) {
      w.__closedBitmaps = (w.__closedBitmaps ?? 0) + 1;
      return close.call(this);
    };
  });
}

/** Sizes the window and waits until the page has laid itself out for it: a change of layout closes what is open. */
async function resize(page: Page, width: number, height: number) {
  await page.setViewportSize({ width, height });
  await page.evaluate(() => new Promise<void>((done) => { requestAnimationFrame(() => requestAnimationFrame(() => done())); }));
}

/** Waits for the list to settle: every day asked for is in, nothing loading. */
async function settled(page: Page, count?: number) {
  await expect.poll(async () => {
    const r = await browserReadout(page);
    return r !== null && !r.loading && r.complete && (count === undefined || r.rows === count);
  }, { timeout: 20_000, message: 'the events list did not settle' }).toBe(true);
}

test.describe('Events browser and row thumbnails', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camA: string;
  let camB: string;
  let all: IncidentItem[] = [];
  let ofA: IncidentItem[] = [];
  let ofB: IncidentItem[] = [];

  test.beforeAll(async () => {
    test.setTimeout(600_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camA = fixture.cameras[0].id;
    camB = fixture.cameras[1].id;

    // Short pre and post roll on the first camera: the scripted walks, 68 s apart, are distinct incidents there and a
    // little over the minute that would group them into one row ("Grouped rows"), so the list
    // keeps a row per walk; event-groups.spec.ts covers grouped rows. The second camera's 70 s post-roll joins all
    // three walks into one incident, so the two cameras hold different counts.
    const roll = async (camera: string, preUs: number, postUs: number) => {
      const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${camera}`);
      const settings = [
        ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
        { key: 'pre_roll_us', value: preUs },
        { key: 'post_roll_us', value: postUs },
      ];
      await fixture.api('PUT', `/cameras/${camera}`, {
        ...current.value.value,
        settings: { main: settings, sub: current.value.value.settings.sub },
      }, { 'If-Match': current.etag ?? '' });
    };
    await roll(camA, 2 * S, 3 * S);
    await roll(camB, 2 * S, 70 * S);

    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 5 * S;
    await fixture.scriptAnalysis([
      walk(base, base + 3 * S),
      walk(base + 68 * S, base + 71 * S),
      walk(base + 136 * S, base + 139 * S),
    ]);
    await expect.poll(async () => (await closedIncidents(fixture, camA)).length, { timeout: 240_000, message: '3 closed incidents on the first camera' }).toBeGreaterThanOrEqual(3);
    await expect.poll(async () => (await closedIncidents(fixture, camB)).length, { timeout: 180_000, message: 'a closed incident on the second camera' }).toBeGreaterThanOrEqual(1);
    await fixture.scriptAnalysis([]);
    // Let anything still open close, so the counts below hold for the whole run.
    await expect.poll(async () => {
      const res = await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=desc&limit=100');
      return res.value.items.every((item) => item.end_us != null);
    }, { timeout: 180_000, message: 'every incident closed' }).toBe(true);
    all = await closedIncidents(fixture);
    ofA = await closedIncidents(fixture, camA);
    ofB = await closedIncidents(fixture, camB);
    // One row per incident: the first camera's walks are a minute or more apart by activity, the second has one.
    for (let i = 1; i < ofA.length; i++) expect(ofA[i - 1].activity_start_us - ofA[i].activity_end_us).toBeGreaterThanOrEqual(60 * S);
    expect(ofB).toHaveLength(1);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  test('lists every camera’s events newest first, with the tab count, strip, summary and camera names', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/`);
    const tab = page.locator('[data-events-tab]').first();
    await expect(tab).toBeVisible();
    await expect(page.locator('[data-events-today]').first()).toHaveText(String(all.length), { timeout: 15_000 });
    // Leaving the grid closes its lanes, and the grid may be opening one at any moment (it moves between main and
    // sub streams under decoder pressure, and tries main again later): an intended teardown, with no picture staying.
    await policy.teardown(async () => {
      await tab.click();
      await expect(page).toHaveURL(`${fixture.origin}/events`);
      await settled(page, all.length);
    });

    expect(await rowIds(page)).toEqual(all.map((item) => item.id));
    await expect(rows(page).first().locator('[data-row-camera]')).toHaveText(fixture.cameras.find((c) => c.id === all[0].camera_id)!.name);
    await expect(page.locator('[data-events-summary]')).toHaveText(`${all.length} · people, vehicles and animals · All cameras · Today`);
    await expect(page.locator('[data-events-total]')).toHaveText(`${all.length} events`);
    // The strip: a week ending today, today pressed and counted.
    await expect(page.locator('[data-day-strip] .days [data-day]')).toHaveCount(7);
    const todayTile = page.locator('[data-day-strip] .days [data-day]').last();
    await expect(todayTile).toHaveAttribute('aria-pressed', 'true');
    await expect(todayTile).toHaveAttribute('data-count', String(all.length));
    await expect(page.locator('[data-day="all"]')).toHaveAttribute('aria-pressed', 'false');
    await expect(page.locator('[data-week="newer"]')).toBeDisabled();
    await expect(page.locator('[data-player-empty]')).toContainText('Pick an event to play it here');
    await policy('the events browser');
  });

  test('the days and filters are in the list’s column, the player has the full height, and nothing in the column is cut off', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);
    const box = async (selector: string) => (await page.locator(selector).first().boundingBox())!;
    for (const [width, column] of [[1440, 360], [1000, 360], [820, 320]] as const) {
      await page.setViewportSize({ width, height: 900 });
      await expect.poll(async () => (await box('section[aria-label="Filters"]')).width).toBe(column);
      const filters = await box('section[aria-label="Filters"]');
      const player = await box('[data-events-player]');
      const list = await box('[data-events-scroll]');
      expect(player.x).toBe(column);
      expect(player.y).toBe(filters.y);
      expect(player.height).toBeGreaterThan(filters.height + list.height);
      expect(list.y).toBeGreaterThanOrEqual(filters.y + filters.height);
      // Everything in the filters lies inside the column but the chips' own scroll, and Filters stays at its right.
      for (const selector of ['[data-week="newer"]', '[data-open-filters]', '[data-clear-filters]', '.days [data-day]:last-child']) {
        const part = await box(selector);
        expect(part.x + part.width, `${selector} at ${width}`).toBeLessThanOrEqual(column - 10);
        if (selector !== '.days [data-day]:last-child') expect(part.height, `${selector} at ${width}`).toBeGreaterThanOrEqual(32);
      }
    }
    // The chips that don't fit scroll sideways to the last one.
    const other = page.locator('[data-filter-bar] [data-class-chip="other"]');
    await other.focus();
    await expect.poll(async () => {
      const chip = (await other.boundingBox())!;
      return chip.x + chip.width <= (await box('[data-open-filters]')).x;
    }).toBe(true);
    await policy('the columns');
  });

  test('the calendar menu makes a plain click add a day or make a range, and Clear puts it back', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const button = page.locator('button[data-day-mode]');
    const menu = page.locator('[data-day-menu]');
    const day = (index: number) => page.locator('[data-day-strip] .days [data-day]').nth(index);
    const today = (await day(6).getAttribute('data-day'))!;
    const pressed = () => page.locator('[data-day-strip] .days [aria-pressed="true"]').count();

    // One day, as it opens; the keys are the menu's while it is open.
    await button.click();
    await expect(menu.locator('[data-day-mode-option="single"]')).toBeFocused();
    await page.keyboard.press('p');
    expect(query(page).has('classes')).toBe(false);
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await expect(menu).toHaveCount(0);
    await expect(button).toBeFocused();
    await expect(button).toHaveAttribute('data-day-mode', 'separate');
    await day(3).click();
    await day(1).click();
    await expect.poll(pressed).toBe(3);
    expect(query(page).get('days')?.split(',')).toEqual([await day(1).getAttribute('data-day'), await day(3).getAttribute('data-day'), today]);
    await day(3).click();
    await expect.poll(pressed).toBe(2);

    // A range in an older week, whose tiles stay in view: one click starts it, the next ends it, a third starts another.
    await button.click();
    await menu.locator('[data-day-mode-option="range"]').click();
    await page.locator('[data-week="older"]').click();
    const older = await Promise.all([0, 1, 2, 3, 4].map(async (index) => (await day(index).getAttribute('data-day'))!));
    await day(4).click();
    await expect.poll(() => query(page).get('days')).toBe(older[4]);
    await day(2).click();
    await expect.poll(() => query(page).get('days')).toBe(older.slice(2).join(','));
    await day(0).click();
    await expect.poll(() => query(page).get('days')).toBe(older[0]);
    await expect(day(4)).toHaveAttribute('data-day', older[4]);

    // An anchor does not outlive a change of day made elsewhere: → moves off the range's start, and the next click starts anew.
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => query(page).get('days')).toBe(older[1]);
    await day(3).click();
    await expect.poll(() => query(page).get('days')).toBe(older[3]);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowLeft');
    await expect.poll(() => query(page).get('days')).toBe(older[2]);
    await day(4).click({ modifiers: ['Shift'] });
    await expect.poll(() => query(page).get('days')).toBe(older.slice(2).join(','));

    await page.locator('[data-clear-filters]').click();
    await expect(page).toHaveURL(`${fixture.origin}/events`);
    await expect(button).toHaveAttribute('data-day-mode', 'single');
    // Esc closes the menu alone, and gives the button the focus.
    await button.click();
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(button).toBeFocused();
    await policy('the day menu');
  });

  test('a phone filters by class in one tap, with Filters beside the classes and everything on the screen', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const chips = page.locator('[data-filter-bar] [data-class-chip]');
    expect(await chips.evaluateAll((each) => each.map((chip) => (chip as HTMLElement).dataset.classChip))).toEqual(['person', 'vehicle', 'animal']);
    const filters = (await page.locator('[data-open-filters]').boundingBox())!;
    for (const chip of await chips.all()) {
      const at = (await chip.boundingBox())!;
      expect(at.x + at.width).toBeLessThanOrEqual(filters.x);
      expect(Math.abs(at.y - filters.y)).toBeLessThanOrEqual(1);
    }
    expect(filters.x + filters.width).toBeLessThanOrEqual(390);
    await chips.nth(1).click();
    await expect.poll(() => query(page).get('classes')).toBe('vehicle');
    await expect(page.locator('[data-filter-badge]')).toHaveText('1');
    await settled(page, 0);
    // Other is in the sheet, and joins the row once chosen.
    await page.locator('[data-open-filters]').click();
    await page.locator('[data-filter-sheet] [data-class-chip="other"]').click();
    await page.locator('[data-sheet-done]').click();
    await expect(chips).toHaveCount(4);
    await policy('the phone’s classes');
  });

  test('a week paged to stays through a change of class, a camera and a picked event, until the days change', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const last = page.locator('[data-day-strip] .days [data-day]').last();
    const today = (await last.getAttribute('data-day'))!;
    await page.locator('[data-week="older"]').click();
    const older = (await last.getAttribute('data-day'))!;
    expect(older).not.toBe(today);
    await page.locator('[data-filter-bar] [data-class-chip="person"]').click();
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await expect(last).toHaveAttribute('data-day', older);
    await page.keyboard.press('c');
    await page.locator(`[data-filter-panel] [data-camera-option="${camA}"]`).click();
    await page.keyboard.press('Escape');
    await expect.poll(() => query(page).get('cams')).toBe(camA);
    await settled(page, ofA.length);
    await rows(page).first().click();
    await expect.poll(() => query(page).get('ev')).toBe(ofA[0].id);
    await expect(last).toHaveAttribute('data-day', older);
    // Clear goes back to today, and to its week.
    await page.locator('[data-clear-filters]').click();
    await expect(last).toHaveAttribute('data-day', today);
    await policy.settle();
    await policy('the week paged to');
  });

  test('on a short window or a phone held sideways, Clear and Show events are on the screen when Filters is open', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    for (const [width, height] of [[844, 390], [1200, 480], [1200, 510], [1200, 600], [1440, 900]] as const) {
      await resize(page, width, height);
      await page.locator('[data-events-scroll]').focus();
      await page.keyboard.press('c');
      for (const selector of ['[data-sheet-clear]', '[data-sheet-done]']) {
        await expect(page.locator(selector), `${selector} at ${width}×${height}`).toBeInViewport({ ratio: 1 });
      }
      await page.locator('[data-sheet-done]').click();
      await expect(page.locator('[data-sheet-done]')).toHaveCount(0);
      await expect(page.locator('[data-open-filters]')).toBeFocused();
    }
    await policy('Filters on a short window');
  });

  test('a selected control shows the keyboard’s focus, one step lighter than it is without', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.goto(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);
    await rows(page).first().click();
    await expect(rows(page).first()).toHaveAttribute('data-selected', 'true');
    await page.mouse.move(1200, 20);
    const controls = ['.days [aria-pressed="true"]', '[data-filter-bar] [data-class-chip="person"]', '[data-open-filters]', '[data-event-row][data-selected="true"]'].map((selector) => page.locator(selector).first());
    const background = (control: Locator) => control.evaluate((el) => getComputedStyle(el).backgroundColor);
    await page.locator('[data-events-scroll]').focus();
    const without = await Promise.all(controls.map(background));
    // Safari's Tab passes buttons over; Option-Tab reaches them.
    const tab = browserName === 'webkit' ? 'Alt+Tab' : 'Tab';
    for (const [index, control] of controls.entries()) {
      await control.focus();
      await page.keyboard.press(tab);
      await page.keyboard.press(tab.replace('Tab', 'Shift+Tab'));
      await expect(control).toBeFocused();
      await expect.poll(() => background(control), { message: `control ${index}` }).toBe('rgba(255, 116, 0, 0.32)');
      expect(without[index]).toBe('rgba(255, 116, 0, 0.18)');
    }
    await policy.settle();
    await policy('focus on what is selected');
  });

  test('a day mode chosen on a wide screen does nothing on a phone, which has no menu to see or change it', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('button[data-day-mode]').click();
    await page.locator('[data-day-mode-option="separate"]').click();
    await resize(page, 390, 844);
    const day = page.locator('[data-day-strip] .days [data-day]').nth(28);
    const key = (await day.getAttribute('data-day'))!;
    await day.click();
    await expect.poll(() => query(page).get('days')).toBe(key);
    await policy('the day mode on a phone');
  });

  test('a held arrow keeps moving in the day menu and the cameras, and Filters opens on its first control but C on its cameras', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const focused = (attribute: string) => page.evaluate((name) => document.activeElement?.getAttribute(name) ?? null, attribute);
    await page.locator('button[data-day-mode]').click();
    await expect.poll(() => focused('data-day-mode-option')).toBe('single');
    // A second keydown with no keyup between is the key's repeat.
    await page.keyboard.down('ArrowDown');
    await page.keyboard.down('ArrowDown');
    await expect.poll(() => focused('data-day-mode-option')).toBe('range');
    await page.keyboard.up('ArrowDown');
    await page.keyboard.press('Escape');
    for (const width of [1440, 390]) {
      await resize(page, width, 844);
      await page.locator('[data-open-filters]').click();
      await expect.poll(() => focused('data-class-chip'), { message: `the button at ${width}` }).toBe('person');
      await page.keyboard.press('Escape');
      await expect(page.locator('[data-sheet-done]')).toHaveCount(0);
      await page.locator('[data-events-scroll]').focus();
      await page.keyboard.press('c');
      await expect.poll(() => focused('data-camera-option'), { message: `C at ${width}` }).toBe('all');
      await page.keyboard.press('Escape');
      await expect(page.locator('[data-sheet-done]')).toHaveCount(0);
    }
    await policy('the menus’ focus');
  });

  test('under a finger no two controls share a place, every one is on the screen, and a day is 44 px wide', async ({ browser }) => {
    const context = await browser.newContext({ viewport: { width: 700, height: 900 }, hasTouch: true, ignoreHTTPSErrors: true });
    const page = await context.newPage();
    try {
      await open(context, page, { width: 700, height: 900 });
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/events?classes=person&ev=${all[0].id}`);
      await settled(page, all.length);
      expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches), 'a coarse pointer').toBe(true);
      for (const [width, height] of [[700, 900], [820, 1180], [1024, 768], [844, 390], [390, 844], [320, 640]] as const) {
        await resize(page, width, height);
        const at = `${width}×${height}`;
        if (width >= 700) await expect(page.locator('[data-player-headline]'), at).toBeVisible();
        const found = await page.evaluate(() => {
          const boxes = [...document.querySelectorAll<HTMLElement>('[aria-label="Filters"] :is(button, a), .p-head :is(button, a)')]
            .filter((el) => !el.closest('.days')).map((el) => ({ name: el.getAttribute('aria-label') ?? el.textContent!.trim(), scrolls: el.closest('.chips') !== null, rect: el.getBoundingClientRect() }));
          const shared: string[] = [];
          boxes.forEach((a, i) => boxes.slice(i + 1).forEach((b) => {
            // The chips scroll under Filters' edge and are clipped there: they are compared with what is above and below.
            const x = Math.min(a.rect.right, b.rect.right) - Math.max(a.rect.left, b.rect.left);
            const y = Math.min(a.rect.bottom, b.rect.bottom) - Math.max(a.rect.top, b.rect.top);
            if (x > 0.5 && y > 0.5 && !(a.scrolls !== b.scrolls && Math.abs(a.rect.top - b.rect.top) < 1)) shared.push(`${a.name} and ${b.name}`);
          }));
          const off = boxes.filter((each) => !each.scrolls && (each.rect.left < 0 || each.rect.right > innerWidth)).map((each) => each.name);
          const small = boxes.filter((each) => each.rect.height < 43.9).map((each) => each.name);
          const days = [...document.querySelectorAll('.days [data-day]')].map((el) => el.getBoundingClientRect().width);
          return { shared, off, small, day: Math.min(...days) };
        });
        expect(found, at).toMatchObject({ shared: [], off: [], small: [] });
        expect(found.day, `a day at ${at}`).toBeGreaterThanOrEqual(44);
        const close = page.locator('[data-close-player]');
        if (width >= 700) await expect(close, at).toBeInViewport({ ratio: 1 });
      }
      await policy.settle();
      await policy('under a finger');
    } finally {
      await context.close();
    }
  });

  test('a row has its time at the right, the camera under the title, the length on the picture only, and no chip the title already says', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const row = rows(page).first();
    await expect(row.locator('[data-row-headline]')).toHaveText('Person');
    await expect(row.locator('.tag')).toHaveCount(0);
    // Nothing empty is left beside the camera's name, where its gap would cut the name short.
    expect(await row.locator('[data-row-meta] > *').count()).toBe(1);
    const length = (await row.locator('[data-row-duration]').textContent())!;
    await expect(row.locator('[data-row-meta]')).not.toContainText(length);
    const place = async (selector: string) => (await row.locator(selector).boundingBox())!;
    const [picture, title, time, camera, whole] = [await place('[data-thumb]'), await place('[data-row-headline]'), await place('[data-row-time]'), await place('[data-row-camera]'), (await row.boundingBox())!];
    expect([picture.width, picture.height]).toEqual([88, 50]);
    expect(Math.round(whole.x + whole.width - time.x - time.width)).toBe(12);
    expect(Math.abs((title.y + title.height / 2) - (time.y + time.height / 2))).toBeLessThan(3);
    expect(camera.y).toBeGreaterThan(title.y);
    expect(camera.x).toBe(title.x);
    await policy('a row');
  });

  test('filters change the list and the address, and survive a reload', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);

    // A class nothing matches: the list empties with the plain message and the address carries it.
    await page.locator('[data-class-chip="vehicle"]').click();
    await expect.poll(() => query(page).get('classes')).toBe('vehicle');
    await settled(page, 0);
    await expect(page.locator('[data-events-empty="no-matches"]')).toContainText('No vehicles');
    await page.locator('[data-empty-clear]').click();
    await expect.poll(() => query(page).has('classes')).toBe(false);
    await settled(page, all.length);

    // People: everything the fixture made (every scripted box is a person).
    await page.locator('[data-class-chip="person"]').click();
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await settled(page, all.length);

    // One camera from the checklist, which counts each camera's events for the chosen days and classes.
    await page.locator('[data-open-filters]').click();
    const menu = page.locator('[data-cameras-menu]');
    await expect(menu.locator(`[data-camera-option="${camA}"] [data-camera-count]`)).toHaveText(String(ofA.length));
    await expect(menu.locator(`[data-camera-option="${camB}"] [data-camera-count]`)).toHaveText(String(ofB.length));
    await menu.locator(`[data-camera-option="${camB}"]`).click();
    await expect.poll(() => query(page).get('cams')).toBe(camB);
    await settled(page, ofB.length);
    expect(await rowIds(page)).toEqual(ofB.map((item) => item.id));
    // One camera chosen: the rows still name it, as the Mac app's do.
    await expect(rows(page).first().locator('[data-row-camera]')).toHaveText(fixture.cameras[1].name);

    // Yesterday alone: nothing; then All 30 days: the camera's events again.
    await page.keyboard.press('Escape');
    const yesterday = page.locator('[data-day-strip] .days [data-day]').nth(5);
    const yesterdayKey = await yesterday.getAttribute('data-day');
    await yesterday.click();
    await expect.poll(() => query(page).get('days')).toBe(yesterdayKey);
    await settled(page, 0);
    await expect(page.locator('[data-search-all]')).toBeVisible();
    await page.locator('[data-search-all]').click();
    await expect.poll(() => query(page).get('days')).toBe('all');
    await settled(page, ofB.length);

    // A reload keeps every filter.
    const before = page.url();
    await page.reload();
    await settled(page, ofB.length);
    expect(page.url()).toBe(before);
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-day="all"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-open-filters]')).toHaveAttribute('aria-pressed', 'true');
    expect(await rowIds(page)).toEqual(ofB.map((item) => item.id));

    // Clear: back to today, every camera, every class, and nothing of it left in the address.
    await page.locator('[data-clear-filters]').click();
    await expect.poll(() => page.url()).toBe(`${fixture.origin}/events`);
    await settled(page, all.length);
    await policy('filters');
  });

  test('a desktop row plays in the embedded camera view, at its first picture', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const target = all[1];
    await rows(page).nth(1).click();

    await expect.poll(() => query(page).get('ev')).toBe(target.id);
    await expect(rows(page).nth(1)).toHaveAttribute('data-selected', 'true');
    const player = page.locator('[data-events-player]');
    await expect(player).toHaveAttribute('data-events-player', 'playing');
    const embedded = player.locator('[data-camera-screen]');
    await expect(embedded).toHaveAttribute('data-camera', target.camera_id);
    await expect(page.locator('[data-player-headline]')).toHaveText(await rows(page).nth(1).locator('[data-row-headline]').innerText());
    await expect(page.locator('[data-open-camera]')).toHaveAttribute('href', `/camera/${target.camera_id}?ev=${target.id}&pick=row&panel=1`);
    // Embedded: no back link, no own events list, no timeline button.
    await expect(embedded.locator('a.back')).toHaveCount(0);
    await expect(embedded.locator('[data-events-list]')).toHaveCount(0);

    await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null, { timeout: 15_000 }).toBe(target.id);
    await expect.poll(async () => {
      const kind = await embedded.getAttribute('data-playback');
      const picture = Number(await embedded.getAttribute('data-picture-us'));
      return kind === 'playing' && Number.isFinite(picture) && picture >= target.start_us - MAIN_FRAME_US;
    }, { timeout: 20_000, message: 'the event did not play from its start' }).toBe(true);
    const picture = Number(await embedded.getAttribute('data-picture-us'));
    expect(picture).toBeLessThanOrEqual(target.end_us! + 2 * S);

    // A reload opens the same event in the player.
    await policy.settle();
    await page.reload();
    await settled(page, all.length);
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    await showsEvent(embedded, target);
    await policy.settle();

    // The close button empties the player and takes the event out of the address.
    await page.locator('[data-close-player]').click();
    await expect(page.locator('[data-player-empty]')).toBeVisible();
    await expect.poll(() => query(page).has('ev')).toBe(false);
    await policy('the embedded player');
  });

  test('a phone row opens the camera view at its event, and back returns to the list', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-browser]')).toHaveAttribute('data-compact', 'true');
    await settled(page, all.length);
    await expect(page.locator('[data-events-player]')).toHaveCount(0);
    await expect(page.locator('[data-day-strip] .days [data-day]')).toHaveCount(30);

    // Filters on a phone live in a sheet that counts what it would show.
    await page.locator('[data-open-filters]').click();
    const sheet = page.locator('[data-filter-sheet]');
    await expect(sheet).toBeVisible();
    await sheet.locator('[data-class-chip="person"]').click();
    await expect(sheet.locator('[data-sheet-done]')).toHaveText(`Show ${all.length} events`);
    await sheet.locator('[data-sheet-done]').click();
    await expect(sheet).toHaveCount(0);
    await expect(page.locator('[data-filter-badge]')).toHaveText('1');

    const target = all[0];
    await rows(page).first().click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${target.camera_id}?ev=${target.id}&pick=row&panel=1`);
    const screen = page.locator('main [data-camera-screen]');
    await expect(screen).toHaveAttribute('data-camera', target.camera_id);
    await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null, { timeout: 15_000 }).toBe(target.id);
    await expect.poll(async () => {
      const picture = Number(await screen.getAttribute('data-picture-us'));
      return Number.isFinite(picture) && picture >= target.start_us - MAIN_FRAME_US;
    }, { timeout: 20_000 }).toBe(true);

    await policy.settle();
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);
    await policy('phone row');
  });

  test('thumbnails are asked for once at the stored width that fits, then come from the cache', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname.startsWith('/v0/snapshots/')) asked.push(`${url.pathname}?${url.searchParams.toString()}`);
    });
    await page.goto(`${fixture.origin}/events?days=all`);
    await settled(page, all.length);

    const withSnapshots = all.filter((item) => item.snapshot);
    expect(withSnapshots.length).toBeGreaterThan(0);
    // An 88 px slot at the page's pixel ratio of 1: the smallest stored width at or above 88, of the subject crop when
    // the snapshot has one, else of the whole picture (the stored 320 px picture).
    const fit = (widths: readonly number[]) => [...widths].filter((w) => w >= 88).sort((a, b) => a - b)[0] ?? Math.max(...widths);
    const ask = (item: IncidentItem) => {
      const subject = item.snapshot!.subject;
      return subject?.widths.length ? { crop: 'subject', width: fit(subject.widths) } : { crop: '', width: fit(item.snapshot!.widths) };
    };
    await expect.poll(() => rows(page).locator('[data-thumb="shown"]').count(), { timeout: 15_000 }).toBe(withSnapshots.length);
    for (const item of withSnapshots) {
      const { crop, width } = ask(item);
      await expect(page.locator(`[data-event-row="${item.id}"] [data-thumb]`)).toHaveAttribute('data-thumb-width', String(width));
      await expect(page.locator(`[data-event-row="${item.id}"] [data-thumb]`)).toHaveAttribute('data-thumb-crop', crop);
    }
    const expected = withSnapshots.map((item) => {
      const { crop, width } = ask(item);
      return `/v0/snapshots/${item.snapshot!.id}?${crop ? `crop=${crop}&` : ''}width=${width}`;
    }).sort();
    expect([...asked].sort()).toEqual(expected);
    const first = await thumbStats(page);
    expect(first?.requested.length).toBe(withSnapshots.length);

    // To a camera's own list and back: the same pictures, no new request.
    // A double-click picks the row (the player starts) and at once opens the camera: the player's sockets may go
    // before they open, on purpose.
    await policy.teardown(async () => {
      await page.locator(`[data-event-row="${ofA[0].id}"]`).dblclick();
      await expect(page).toHaveURL(new RegExp(`/camera/${camA}\\?ev=`));
    }, page.locator('main [data-camera-screen]'));
    // The camera opens with its timeline alone, as the Mac app's: V for its events.
    await page.keyboard.press('v');
    await expect.poll(() => page.locator('[data-events-list] [data-thumb="shown"]').count(), { timeout: 15_000 }).toBeGreaterThan(0);
    await policy.settle();
    await page.goBack();
    await settled(page, all.length);
    await expect.poll(() => rows(page).locator('[data-thumb="shown"]').count(), { timeout: 15_000 }).toBe(withSnapshots.length);
    expect([...asked].sort()).toEqual(expected);
    const after = await thumbStats(page);
    expect(after?.requested.length).toBe(withSnapshots.length);
    expect(after!.hits).toBeGreaterThan(first!.hits);
    await policy('thumbnails');
  });

  test('keys: arrows pick and play, P V A the classes, C the cameras, X clears, Esc closes, Enter opens the camera', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();

    // Each pick plays before the next key (its picture shown, every socket open).
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => query(page).get('ev')).toBe(all[0].id);
    await showsEvent(embedded, all[0]);
    await policy.settle();
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => query(page).get('ev')).toBe(all[1].id);
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    await showsEvent(embedded, all[1]);
    await policy.settle();
    await page.keyboard.press('ArrowUp');
    await expect.poll(() => query(page).get('ev')).toBe(all[0].id);
    await showsEvent(embedded, all[0]);
    await policy.settle();

    await page.keyboard.press('v');
    await expect.poll(() => query(page).get('classes')).toBe('vehicle');
    await settled(page, 0);
    await page.keyboard.press('a');
    await expect.poll(() => query(page).get('classes')).toBe('animal,vehicle');
    await page.keyboard.press('x');
    await expect.poll(() => query(page).has('classes')).toBe(false);
    await settled(page, all.length);
    await page.keyboard.press('p');
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');
    await page.keyboard.press('p');
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'false');

    await page.keyboard.press('c');
    await expect(page.locator('[data-cameras-menu]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-cameras-menu]')).toHaveCount(0);
    // Esc again closes the player.
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-player-empty]')).toBeVisible();
    await expect.poll(() => query(page).has('ev')).toBe(false);

    // ← → with the list focused: the day before, then back to today.
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowLeft');
    await expect.poll(() => query(page).has('days')).toBe(true);
    await settled(page, 0);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => query(page).has('days')).toBe(false);
    await settled(page, all.length);

    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => query(page).get('ev')).toBe(all[0].id);
    await showsEvent(embedded, all[0]);
    await policy.settle();
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${all[0].camera_id}?ev=${all[0].id}&pick=row&panel=1`);
    await policy('keys');
  });
  test('the player’s Previous and Next buttons step the rows as ↑ and ↓ do, and are disabled at the ends', async ({ context, page, browserName }) => {
    await open(context, page);
    const policy = await watch(page);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    const previous = page.locator('[data-player-previous]');
    const next = page.locator('[data-player-next]');
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    // No event picked: no player header, so no buttons.
    await expect(previous).toHaveCount(0);

    // The newest row: Previous has nowhere to go, Next does.
    await rows(page).first().click();
    await expect.poll(() => query(page).get('ev')).toBe(all[0].id);
    await showsEvent(embedded, all[0]);
    await expect(previous).toBeDisabled();
    await expect(next).toBeEnabled();
    await expect(previous).toHaveAttribute('aria-label', 'Previous event');
    await expect(next).toHaveAttribute('aria-label', 'Next event');
    await policy.settle();

    // Next plays the next older row; Previous goes back.
    await next.click();
    await expect.poll(() => query(page).get('ev')).toBe(all[1].id);
    await showsEvent(embedded, all[1]);
    await expect(previous).toBeEnabled();
    await policy.settle();
    await previous.click();
    await expect.poll(() => query(page).get('ev')).toBe(all[0].id);
    await showsEvent(embedded, all[0]);
    await policy.settle();

    // The oldest row: Next is disabled, Previous goes back to the one before it.
    await rows(page).last().click();
    await expect.poll(() => query(page).get('ev')).toBe(all[all.length - 1].id);
    await showsEvent(embedded, all[all.length - 1]);
    await expect(next).toBeDisabled();
    await expect(previous).toBeEnabled();
    await policy.settle();
    await previous.click();
    await expect.poll(() => query(page).get('ev')).toBe(all[all.length - 2].id);
    await showsEvent(embedded, all[all.length - 2]);
    await policy.settle();

    // The keyboard reaches them, and a focused one is no ring: it looks as it does hovered. Reach
    // Previous by Tab (Shift+Tab from Next), so it is focused by keyboard, and compare it with the same button hovered.
    const look = (button: Locator) => button.evaluate((el) => {
      const style = getComputedStyle(el);
      return { background: style.backgroundColor + style.backgroundImage, outline: style.outlineStyle, ring: style.boxShadow, focusVisible: el.matches(':focus-visible') };
    });
    await page.mouse.move(0, 0);
    await next.focus();
    // WebKit on macOS Tabs to form fields only; Option+Tab reaches every control, as in Safari.
    await page.keyboard.press(browserName === 'webkit' ? 'Alt+Shift+Tab' : 'Shift+Tab');
    await expect(previous).toBeFocused();
    const focused = await look(previous);
    expect(focused.focusVisible).toBe(true);
    expect(focused.outline).toBe('none');
    expect(focused.ring).toBe('none');
    await previous.evaluate((el) => (el as HTMLElement).blur());
    const resting = await look(previous);
    await previous.hover();
    const hovered = await look(previous);
    expect(hovered.background).not.toBe(resting.background);
    expect(focused.background).toBe(hovered.background);
    await policy('the player’s buttons');
  });

  test('the class and camera filters are remembered for the next visit, the screen opens on today, and a camera that is gone is dropped', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => asked.push(request.url()));
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);

    await page.locator('[data-class-chip="person"]').click();
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await page.locator('[data-open-filters]').click();
    await page.locator(`[data-cameras-menu] [data-camera-option="${camB}"]`).click();
    await expect.poll(() => query(page).get('cams')).toBe(camB);
    await settled(page, ofB.length);
    await page.keyboard.press('Escape');
    // Choosing a day is not remembered.
    await page.locator('[data-day="all"]').click();
    await expect.poll(() => query(page).get('days')).toBe('all');
    await settled(page, ofB.length);
    await expect.poll(() => page.evaluate(() => localStorage.getItem('sw.device.eventsClasses'))).toBe('["person"]');
    expect(await page.evaluate(() => localStorage.getItem('sw.device.eventsCameras'))).toBe(JSON.stringify([camB]));

    // A visit with a bare address: the same filters, on today.
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(() => query(page).get('cams')).toBe(camB);
    expect(query(page).get('classes')).toBe('person');
    expect(query(page).has('days')).toBe(false);
    await settled(page, ofB.length);
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-open-filters]')).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-day-strip] .days [data-day]').last()).toHaveAttribute('aria-pressed', 'true');
    expect(await rowIds(page)).toEqual(ofB.map((item) => item.id));

    // A link names its own filters, or an event: it is not narrowed by the remembered ones.
    await page.goto(`${fixture.origin}/events?cams=${camA}`);
    await settled(page, ofA.length);
    expect(query(page).get('cams')).toBe(camA);
    expect(query(page).has('classes')).toBe(false);
    await page.goto(`${fixture.origin}/events?ev=${all[0].id}`);
    await settled(page, all.length);
    expect(query(page).has('cams')).toBe(false);
    expect(query(page).has('classes')).toBe(false);
    await showsEvent(page.locator('[data-events-player] [data-camera-screen]'), all[0]);
    await policy.settle();

    // A link that names days is its own too, and so is its reload: nothing remembered is added to it.
    await page.goto(`${fixture.origin}/events?days=all`);
    await settled(page, all.length);
    expect(query(page).has('classes')).toBe(false);
    expect(query(page).has('cams')).toBe(false);
    await page.reload();
    await settled(page, all.length);
    expect(page.url()).toBe(`${fixture.origin}/events?days=all`);

    // Choosing a day on a link's own filters does not replace what is remembered.
    await page.goto(`${fixture.origin}/events?cams=${camA}`);
    await settled(page, ofA.length);
    await page.locator('[data-day-strip] .days [data-day]').nth(5).click();
    await expect.poll(() => query(page).has('days')).toBe(true);
    await page.locator('[data-day="all"]').click();
    await expect.poll(() => query(page).get('days')).toBe('all');
    expect(await page.evaluate(() => localStorage.getItem('sw.device.eventsCameras'))).toBe(JSON.stringify([camB]));
    expect(await page.evaluate(() => localStorage.getItem('sw.device.eventsClasses'))).toBe('["person"]');

    // Clear forgets them.
    await page.goto(`${fixture.origin}/events`);
    await settled(page, ofB.length);
    await page.locator('[data-clear-filters]').click();
    await expect.poll(() => page.url()).toBe(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    expect(page.url()).toBe(`${fixture.origin}/events`);
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'false');

    // Back to an entry that was bare keeps it bare: what is remembered is not applied over it, and the entry's place stays.
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.evaluate(() => localStorage.setItem('sw.device.eventsClasses', '["person"]'));
    await page.locator('a[href="/settings"]').first().click();
    await expect(page).toHaveURL(/\/settings/);
    await page.goBack();
    await expect(page.locator('[data-events-list]')).toBeVisible();
    await settled(page, all.length);
    expect(page.url()).toBe(`${fixture.origin}/events`);
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'false');
    await page.evaluate(() => localStorage.setItem('sw.device.eventsClasses', '[]'));

    // A remembered camera that does not exist (removed, or one this person cannot play back) is dropped, from the
    // address and from what is remembered, and is never asked for.
    await page.evaluate(() => localStorage.setItem('sw.device.eventsCameras', JSON.stringify(['no-such-camera'])));
    asked.length = 0;
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await expect.poll(() => page.evaluate(() => localStorage.getItem('sw.device.eventsCameras'))).toBe('[]');
    expect(query(page).has('cams')).toBe(false);
    await expect(page.locator('[data-open-filters]')).toHaveAttribute('aria-pressed', 'false');
    expect(asked.filter((url) => url.includes('no-such-camera'))).toEqual([]);
    await policy('remembered filters');
  });

  test('a cold load holds the list until the catalog confirms the remembered cameras, then loads it once; Clear and the timeout end the hold', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const mirror = await holdableMirror(page);
    const listRequests: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      // The screen's own: its list, and its strip's 30 days. The tab's count of one day is the frame's.
      const strip = url.pathname === '/v0/activity/days' && url.searchParams.get('from') !== url.searchParams.get('to');
      if (url.pathname === '/v0/incidents' || strip) listRequests.push(url.pathname + url.search);
    });
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.evaluate((id) => {
      localStorage.setItem('sw.device.eventsClasses', '["person"]');
      localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
    }, camB);

    // A new visit with the mirror held: the classes are in the address, the cameras wait, and nothing is asked for.
    mirror.hold();
    listRequests.length = 0;
    // (Another address first: the same one again would be a reload, which opens as it was.)
    await page.goto(`${fixture.origin}/events?days=all`);
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await page.waitForTimeout(1_500);
    expect(query(page).has('cams')).toBe(false);
    expect(listRequests).toEqual([]);
    await expect(page.locator('[data-events-list]')).toBeVisible();
    // The list says it is loading (skeletons), never that nothing matches, with a Clear filters button that forgets the kept ones.
    await expect(page.locator('[data-events-skeleton]').first()).toBeVisible();
    await expect(page.locator('[data-events-empty]')).toHaveCount(0);
    await expect(page.locator('[data-empty-clear]')).toHaveCount(0);

    // The catalog comes: the cameras go in the address and the list loads once, already filtered.
    mirror.release();
    await expect.poll(() => query(page).get('cams')).toBe(camB);
    await settled(page, ofB.length);
    expect(listRequests.length).toBeGreaterThan(0);
    expect(listRequests.filter((each) => !each.includes(`cameras=${camB}`))).toEqual([]);

    // Clear while the cameras wait ends the wait, forgets them, and the catalog's arrival adds nothing.
    mirror.hold();
    listRequests.length = 0;
    // (Another address first: the same one again would be a reload, which opens as it was.)
    await page.goto(`${fixture.origin}/events?days=all`);
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await page.locator('[data-clear-filters]').click();
    await expect.poll(() => page.url()).toBe(`${fixture.origin}/events`);
    await settled(page, all.length);
    mirror.release();
    await page.waitForTimeout(500);
    expect(page.url()).toBe(`${fixture.origin}/events`);
    expect(listRequests.filter((each) => each.includes('cameras='))).toEqual([]);
    expect(await page.evaluate(() => localStorage.getItem('sw.device.eventsCameras'))).toBe('[]');

    // A catalog that does not come: after a few seconds the list loads without the cameras, and nothing is forgotten.
    await page.evaluate((id) => {
      localStorage.setItem('sw.device.eventsClasses', '["person"]');
      localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
    }, camB);
    mirror.hold();
    await page.goto(`${fixture.origin}/events?days=all`);
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await settled(page, all.length);
    expect(query(page).has('cams')).toBe(false);
    expect(await page.evaluate(() => localStorage.getItem('sw.device.eventsCameras'))).toBe(JSON.stringify([camB]));
    mirror.release();
    await policy.settle();
    await policy('the held catalog');
  });

  test('Back, Forward and a reload keep the address and the list’s place; the Events tab and a page opened by address open fresh', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 420 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    // Something is remembered after this entry was opened bare.
    await page.evaluate(() => localStorage.setItem('sw.device.eventsClasses', '["person"]'));
    const list = page.locator('[data-events-scroll]');
    await list.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    const scrolled = await list.evaluate((el) => el.scrollTop);
    expect(scrolled).toBeGreaterThan(20);
    // The place is written a moment after the scroll.
    await expect.poll(() => page.evaluate(() => (history.state as { swEventsPlace?: { scrollTop: number } } | null)?.swEventsPlace?.scrollTop ?? null)).toBeGreaterThan(20);

    // A reload keeps the address, the unfiltered list and its place.
    await page.reload();
    await settled(page, all.length);
    expect(page.url()).toBe(`${fixture.origin}/events`);
    await expect(page.locator('[data-filter-badge]')).toHaveCount(0);
    await expect.poll(async () => Math.abs((await list.evaluate((el) => el.scrollTop)) - scrolled), { timeout: 15_000 }).toBeLessThanOrEqual(1);
    expect(await page.evaluate(() => (history.state as { swEventsPlace?: unknown } | null)?.swEventsPlace !== undefined)).toBe(true);

    // Open a camera, reload it, and come Back across the reload: still unfiltered, in the same place.
    await rows(page).last().click();
    await expect(page).toHaveURL(new RegExp('/camera/[^?]+\\?ev='));
    const camera = page.locator('[data-camera-screen]');
    await expect(camera).not.toHaveAttribute('data-picture-us', '', { timeout: 15_000 });
    await policy.settle();
    await page.reload();
    await expect(camera).not.toHaveAttribute('data-picture-us', '', { timeout: 15_000 });
    await policy.settle();
    await page.goBack();
    await expect(list).toBeVisible();
    await settled(page, all.length);
    expect(page.url()).toBe(`${fixture.origin}/events`);
    await expect(page.locator('[data-filter-badge]')).toHaveCount(0);
    await expect.poll(async () => Math.abs((await list.evaluate((el) => el.scrollTop)) - scrolled), { timeout: 15_000 }).toBeLessThanOrEqual(1);
    await policy('Back across a reload');

    // The Events tab from another Events address opens fresh: the remembered classes apply (wide screen).
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${fixture.origin}/events?cams=${camA}`);
    await settled(page, ofA.length);
    expect(query(page).has('classes')).toBe(false);
    await page.locator('[data-events-tab]').first().click();
    await expect.poll(() => query(page).get('classes')).toBe('person');
    expect(query(page).has('cams')).toBe(false);
    await settled(page, all.length);
    await policy.settle();
    await policy('the Events tab');
  });

  test('a Next waiting for a page is let go when the route moves off the event, and the page then adds nothing to it', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    // The list's first page says another follows; that page is held, then holds one older incident.
    let release: (() => void) | undefined;
    const held = new Promise<void>((done) => { release = done; });
    let extra: IncidentItem | undefined;
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      if (url.searchParams.has('cameras') || route.request().method() !== 'GET') return route.fallback();
      if (url.searchParams.get('cursor') === 'held') {
        await held;
        const last = all[all.length - 1];
        // Far enough back to be a row of its own, and no further: an hour back is yesterday until one in the morning.
        const back = last.activity_end_us - last.activity_start_us + 90 * S;
        extra = { ...last, id: randomUUID(), start_us: last.start_us - back, end_us: (last.end_us ?? last.start_us) - back, activity_start_us: last.activity_start_us - back, activity_end_us: last.activity_end_us - back };
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [extra], next_cursor: null }) });
      }
      const response = await route.fetch();
      const body = await response.json() as IncidentPage;
      return route.fulfill({ response, json: { ...body, next_cursor: 'held' } });
    });
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(async () => (await browserReadout(page))?.rows ?? 0).toBe(all.length);
    await rows(page).last().click();
    await expect.poll(() => query(page).get('ev')).toBe(all[all.length - 1].id);
    await showsEvent(embedded, all[all.length - 1]);
    await policy.settle();
    await page.locator('[data-player-next]').click();
    // The Events tab moves the address off the event (the route, not a click in the list) while the page is out; then the page arrives.
    await page.locator('[data-events-tab]').first().click();
    await expect.poll(() => query(page).has('ev')).toBe(false);
    release?.();
    await expect.poll(async () => (await browserReadout(page))?.rows ?? 0).toBe(all.length + 1);
    await page.waitForTimeout(500);
    expect(query(page).has('ev')).toBe(false);
    await expect(page.locator('[data-player-empty]')).toBeVisible();
    await policy('a step let go');
  });

  test('a hold for kept cameras belongs to its entry: Back to another Events address ends it, and the catalog then narrows nothing', async ({ context, page }) => {
    await open(context, page);
    await watch(page);
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.evaluate((id) => {
      localStorage.setItem('sw.device.eventsClasses', '[]');
      localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
    }, camB);

    // An Events address of its own, then the Events tab opens fresh with the kept cameras waiting on the catalog.
    mirror.hold();
    await page.goto(`${fixture.origin}/events?classes=person`);
    await expect(page.locator('[data-events-list]')).toBeVisible();
    await page.locator('[data-events-tab]').first().click();
    await expect.poll(() => page.url()).toBe(`${fixture.origin}/events`);
    // Back to the entry before it ends the hold: that address is its own.
    await page.goBack();
    await expect.poll(() => page.url()).toBe(`${fixture.origin}/events?classes=person`);
    mirror.release();
    await page.waitForTimeout(1_500);
    expect(page.url()).toBe(`${fixture.origin}/events?classes=person`);
    expect(await page.evaluate(() => localStorage.getItem('sw.device.eventsCameras'))).toBe(JSON.stringify([camB]));
  });

  test('coming back to Events with kept cameras while the grants are not current asks for nothing until they are, then once, with the kept cameras', async ({ context, page }) => {
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    const viewer = randomUUID();
    const grants = (playbackA: boolean) => [{ camera_id: camA, live: true, playback: playbackA }, { camera_id: camB, live: true, playback: true }];
    const created = await fixture.user(viewer, { role: 'viewer', name: 'Two cameras', grants: grants(true) });
    await context.addCookies([await fixture.sessionCookie(viewer)]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await watch(page);
    await page.goto(`${fixture.origin}/events?cams=${camA}`);
    await settled(page, ofA.length);
    // Leave for the grid in the app: the Events loaders are kept, paused, with the camera A list.
    await page.locator('nav[aria-label="Primary"] a[href="/"]').first().click();
    await expect.poll(() => new URL(page.url()).pathname).toBe('/');
    // Camera B is kept (what another tab of this browser chose; the screen is told as it is by the storage event).
    await page.evaluate((id) => {
      localStorage.setItem('sw.device.eventsClasses', '[]');
      localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
      for (const key of ['sw.device.eventsClasses', 'sw.device.eventsCameras']) {
        window.dispatchEvent(new StorageEvent('storage', { key, newValue: localStorage.getItem(key), storageArea: localStorage }));
      }
    }, camB);
    // The grants change: the mirror resets, and the page's read of its session waits.
    const heldSession: (() => Promise<void>)[] = [];
    await page.route('**/v0/session', (route) => { heldSession.push(() => route.continue().catch(() => {})); });
    await fixture.user(viewer, { role: 'viewer', name: 'Two cameras', grants: grants(false) }, created.etag ?? '"1"');
    await expect.poll(() => heldSession.length, { message: 'the grants went stale: the page reads its session again', intervals: [20] }).toBeGreaterThan(0);

    const asked: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      const strip = url.pathname === '/v0/activity/days' && url.searchParams.get('from') !== url.searchParams.get('to');
      if (url.pathname === '/v0/incidents' || strip) asked.push(url.pathname + url.search);
    });
    await page.locator('[data-events-tab]').first().click();
    await page.waitForTimeout(1_500);
    expect(asked, 'nothing is asked for while the grants are not current').toEqual([]);
    await expect(page.locator('[data-events-skeleton]').first()).toBeVisible();
    await expect(page.locator('[data-events-empty]')).toHaveCount(0);

    for (const release of heldSession.splice(0)) await release();
    await expect.poll(() => query(page).get('cams'), { timeout: 15_000 }).toBe(camB);
    await settled(page, ofB.length);
    expect(asked.length).toBeGreaterThan(0);
    expect(asked.filter((each) => !each.includes(`cameras=${camB}`))).toEqual([]);
  });

  test('the screen’s own clean-up of the address does not end the hold for kept cameras', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    await watch(page);
    const mirror = await holdableMirror(page);
    const original = (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value;
    const setViewing = async (change: Partial<Viewing>) => {
      const now = await fixture.api<Item_for_Viewing>('GET', '/viewing');
      await fixture.api('PUT', '/viewing', { ...now.value.value, ...change }, { 'If-Match': now.etag ?? '' });
    };
    const asked: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      const strip = url.pathname === '/v0/activity/days' && url.searchParams.get('from') !== url.searchParams.get('to');
      if (url.pathname === '/v0/incidents' || strip) asked.push(url.pathname + url.search);
    });
    try {
      await setViewing({ plain_motion: 'hidden' });
      await page.goto(`${fixture.origin}/events`);
      await settled(page, all.length);

      // Kept: Motion (which the server's Hidden setting takes out of the address once it is known) and camera B.
      await page.evaluate((id) => {
        localStorage.setItem('sw.device.eventsClasses', '["motion"]');
        localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
      }, camB);
      mirror.hold();
      asked.length = 0;
      await page.goto(`${fixture.origin}/events?days=all`);
      await page.goto(`${fixture.origin}/events`);
      // The screen may take Motion out of the address on its own while the catalog is out (as the server's Hidden setting
      // is known, or not): that is its own change, and the list stays held.
      await page.waitForTimeout(2_000);
      expect(asked).toEqual([]);
      mirror.release();
      // The screen takes Motion out of the address itself, and the hold carries on to the cameras.
      await expect.poll(() => query(page).get('cams'), { timeout: 15_000 }).toBe(camB);
      expect(query(page).has('classes')).toBe(false);
      await settled(page, ofB.length);
      expect(asked.filter((each) => !each.includes(`cameras=${camB}`))).toEqual([]);

    } finally {
      mirror.release();
      await setViewing({ plain_motion: original.plain_motion });
    }
  });

  test('the Events tab pressed on the address it is already on does not end the hold for kept cameras', async ({ context, page }) => {
    await open(context, page);
    await watch(page);
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const asked: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      const strip = url.pathname === '/v0/activity/days' && url.searchParams.get('from') !== url.searchParams.get('to');
      if (url.pathname === '/v0/incidents' || strip) asked.push(url.pathname + url.search);
    });
    await page.evaluate((id) => {
      localStorage.setItem('sw.device.eventsClasses', '[]');
      localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
    }, camB);
    mirror.hold();
    asked.length = 0;
    await page.goto(`${fixture.origin}/events?days=all`);
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-skeleton]').first()).toBeVisible();
    // The router reports it as a replace to the same address.
    await page.locator('[data-events-tab]').first().click();
    await page.waitForTimeout(1_000);
    await expect(page.locator('[data-events-skeleton]').first()).toBeVisible();
    expect(asked).toEqual([]);
    mirror.release();
    await expect.poll(() => query(page).get('cams'), { timeout: 15_000 }).toBe(camB);
    await settled(page, ofB.length);
  });

  test('a hold that starts while the screen stays mounted pauses the loaders, so the old query is not asked for during it', async ({ context, page }) => {
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    const viewer = randomUUID();
    const grants = (playbackA: boolean) => [{ camera_id: camA, live: true, playback: playbackA }, { camera_id: camB, live: true, playback: true }];
    const created = await fixture.user(viewer, { role: 'viewer', name: 'Two cameras', grants: grants(true) });
    await context.addCookies([await fixture.sessionCookie(viewer)]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await watch(page);
    await page.goto(`${fixture.origin}/events?days=all`);
    await settled(page, all.length);
    await page.evaluate((id) => {
      localStorage.setItem('sw.device.eventsClasses', '[]');
      localStorage.setItem('sw.device.eventsCameras', JSON.stringify([id]));
      for (const key of ['sw.device.eventsClasses', 'sw.device.eventsCameras']) {
        window.dispatchEvent(new StorageEvent('storage', { key, newValue: localStorage.getItem(key), storageArea: localStorage }));
      }
    }, camB);
    // The list's answers wait, so the loaders still have work to do when the hold starts.
    const answers: (() => Promise<void>)[] = [];
    let waitAnswers = false;
    await page.route(/\/v0\/(incidents|activity\/days)\?/, async (route) => {
      if (!waitAnswers) return route.fallback();
      answers.push(() => route.fallback().catch(() => {}));
    });
    const heldSession: (() => Promise<void>)[] = [];
    await page.route('**/v0/session', (route) => { heldSession.push(() => route.continue().catch(() => {})); });
    waitAnswers = true;
    await fixture.user(viewer, { role: 'viewer', name: 'Two cameras', grants: grants(false) }, created.etag ?? '"1"');
    await expect.poll(() => heldSession.length, { intervals: [20] }).toBeGreaterThan(0);
    await expect.poll(() => answers.length, { message: 'the mirror reset asks the loaders to load again' }).toBeGreaterThan(0);

    // The Events tab from another Events address: the hold starts here, on the same screen, the grants not current.
    const asked: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname === '/v0/incidents' || url.pathname === '/v0/activity/days') asked.push(url.pathname + url.search);
    });
    await page.locator('[data-events-tab]').first().click();
    await expect(page.locator('[data-events-skeleton]').first()).toBeVisible();
    waitAnswers = false;
    for (const answer of answers.splice(0)) await answer();
    await page.waitForTimeout(1_500);
    expect(asked, 'the paused loaders ask for nothing, whatever the old answers bring').toEqual([]);
    for (const release of heldSession.splice(0)) await release();
    await expect.poll(() => query(page).get('cams'), { timeout: 15_000 }).toBe(camB);
  });

  test('B and the player’s other keys do nothing while the Cameras filter is open', async ({ context, page }) => {
    await open(context, page);
    await watch(page);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    const boxes = embedded.locator('[data-boxes-button]');
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowDown');
    await showsEvent(embedded, all[0]);
    await expect(boxes).toHaveAccessibleName('Boxes');
    // The filter open, focus on its first row: B is not the player's.
    await page.keyboard.press('c');
    await expect(page.locator('[data-cameras-menu]')).toBeVisible();
    await expect(page.locator('[data-cameras-menu] [data-camera-option="all"]')).toBeFocused();
    await page.keyboard.press('b');
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-cameras-menu]')).toHaveCount(0);
    await expect(boxes).toHaveAccessibleName('Boxes');
    expect(await page.evaluate(() => localStorage.getItem('sw.device.boxes'))).toBeNull();
    // Closed, B is the player's again.
    await page.keyboard.press('b');
    await expect(boxes).toHaveAccessibleName('Boxes off');
    await page.keyboard.press('b');
    await expect(boxes).toHaveAccessibleName('Boxes');
  });

  test('in the player only Space and , . reach the picture: the transport’s keys are the browser’s', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowDown');
    await showsEvent(embedded, all[0]);
    await policy.settle();
    // The focus off the list (where ← → are the day's): on the page itself.
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    // Space pauses, and plays again.
    await page.keyboard.press('Space');
    await expect(embedded).toHaveAttribute('data-playback', 'paused');
    const paused = Number(await embedded.getAttribute('data-playhead-us'));
    // The transport's keys, the timeline's zoom and [ ] do nothing in the player: R G ← → PgUp J L - = ] S.
    const span = await embedded.getAttribute('data-view-span-us');
    for (const key of ['r', 'g', 'ArrowLeft', 'ArrowRight', 'PageUp', 'j', 'l', '-', '=', ']', 's']) await page.keyboard.press(key);
    await expect(embedded).toHaveAttribute('data-timeline', 'recorded');
    await expect(embedded).toHaveAttribute('data-playback', 'paused');
    // Paused, the playhead settles on the picture shown (a frame either way); a jump would move it 10 s or more.
    expect(Math.abs(Number(await embedded.getAttribute('data-playhead-us')) - paused)).toBeLessThan(S);
    expect(await embedded.getAttribute('data-view-span-us')).toBe(span);
    await expect(page.locator('[data-dock-toast]')).toHaveCount(0);
    expect(query(page).get('ev')).toBe(all[0].id);
    // , and . step one picture while paused.
    const picture = async () => Number(await embedded.getAttribute('data-picture-us'));
    const before = await picture();
    await page.keyboard.press('.');
    await expect.poll(picture).toBeGreaterThan(before);
    await page.keyboard.press('Space');
    await expect(embedded).toHaveAttribute('data-playback', 'playing');
    await policy('player keys');
  });

  test('[ and ] in the camera view open the previous and next event on its timeline, and ] past the newest goes live', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const screen = page.locator('[data-camera-screen]');
    await page.goto(`${fixture.origin}/camera/${camA}?panel=1&events=1`);
    await expect(page.locator('[data-track-slider]')).toBeVisible({ timeout: 30_000 });
    // The camera's events are on its timeline (its list holds them too).
    await expect(page.locator('[data-events] [data-event-row]')).toHaveCount(ofA.length, { timeout: 20_000 });
    // The track loads its events apart from the list: [ steps through the track's.
    await expect.poll(async () => (await cameraReadout(page))?.events.trackEvents ?? 0, { timeout: 15_000 }).toBeGreaterThanOrEqual(ofA.length);
    // The fixture keeps recording and its track holds events the closed list above leaves out, so the steps are checked
    // against each other: from live, [ opens the newest event, [ at once again (within 3 s of its start) the one before,
    // ] the newer again, and ] past the newest goes live.
    const selected = () => screen.getAttribute('data-selected-event');
    await page.keyboard.press('[');
    await expect.poll(selected).toBeTruthy();
    const newest = (await selected())!;
    await page.keyboard.press('[');
    await expect.poll(selected).not.toBe(newest);
    const before = (await selected())!;
    expect(before).toBeTruthy();
    await showsEvent(screen, { id: before, start_us: 0 } as IncidentItem);
    await page.keyboard.press(']');
    await expect(screen).toHaveAttribute('data-selected-event', newest);
    await showsEvent(screen, { id: newest, start_us: 0 } as IncidentItem);
    // Events recorded since the first [ lie between it and now: ] steps through them, then goes live.
    for (let i = 0; i < 10 && (await screen.getAttribute('data-timeline')) !== 'live'; i++) {
      const at = await selected();
      await page.keyboard.press(']');
      await expect.poll(async () => (await screen.getAttribute('data-timeline')) === 'live' || (await selected()) !== at).toBe(true);
    }
    await expect(screen).toHaveAttribute('data-timeline', 'live');
    await policy.settle();
    await policy('[ ]');
  });

  test('[ with the timeline down, before any of it has loaded, opens the newest event', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const screen = page.locator('[data-camera-screen]');
    await page.goto(`${fixture.origin}/camera/${camA}`);
    await expect(screen).toHaveAttribute('data-timeline', 'live', { timeout: 30_000 });
    // The camera known (its name in the switcher): the screen's keys wait for it while the page loads.
    await expect(page.locator('#camera-name')).toHaveText(fixture.cameras[0].name, { timeout: 30_000 });
    expect(query(page).has('panel')).toBe(false);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('[');
    await expect.poll(() => screen.getAttribute('data-selected-event'), { timeout: 10_000 }).toBeTruthy();
    await expect(screen).toHaveAttribute('data-timeline', 'recorded');
    const picked = (await screen.getAttribute('data-selected-event'))!;
    // The newest object event of the camera, or one the fixture recorded since (it keeps recording).
    const newest = (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${camA}&kinds=object&order=desc&limit=20`)).value.items.map((item) => item.id);
    expect(newest).toContain(picked);
    await policy.settle();
    await policy('[ cold');
  });

  test('a [ whose reply is held while ← seeks does nothing when the reply comes', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const screen = page.locator('[data-camera-screen]');
    // The step's own request (from live: newest first, 20, up to now) is held until the test lets it go.
    let armed = false;
    let held = 0;
    let answered = false;
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    await page.route('**/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      const step = armed && url.searchParams.get('order') === 'desc' && url.searchParams.get('limit') === '20' && !url.searchParams.has('start_us');
      if (step) {
        armed = false;
        held++;
        await gate;
      }
      await route.continue().catch(() => {});
      if (step) answered = true;
    });
    await page.goto(`${fixture.origin}/camera/${camA}?panel=1&events=1`);
    await expect(page.locator('[data-track-slider]')).toBeVisible({ timeout: 30_000 });
    await expect(page.locator('#camera-name')).toHaveText(fixture.cameras[0].name, { timeout: 30_000 });
    await expect(screen).toHaveAttribute('data-timeline', 'live');
    await page.locator('main[data-screen]').focus();
    armed = true;
    await page.keyboard.press('[');
    await expect.poll(() => held).toBe(1);
    // ← seeks 10 s back while the step waits: the step is the screen's no longer.
    await page.keyboard.press('ArrowLeft');
    await expect(screen).toHaveAttribute('data-timeline', 'recorded');
    const playhead = Number(await screen.getAttribute('data-playhead-us'));
    release();
    await expect.poll(() => answered).toBe(true);
    // Two frames for anything the reply would set off.
    await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    expect(await screen.getAttribute('data-selected-event')).toBeFalsy();
    expect(Math.abs(Number(await screen.getAttribute('data-playhead-us')) - playhead)).toBeLessThan(5 * S);
    await policy.settle();
    await policy('[ held, then ←');
  });

  test('in the player the timeline is no keyboard slider, and ↑ ↓ with the focus in the player still step the rows', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => query(page).get('ev')).toBe(all[0].id);
    await showsEvent(embedded, all[0]);
    await policy.settle();
    // Its track takes no focus and says no slider: its keys would not move it there.
    await expect(embedded.locator('[data-track-slider]')).toHaveCount(0);
    await expect(embedded.locator('[role="slider"]:not(input)')).toHaveCount(0);
    expect(await embedded.locator('.track').first().evaluate((track) => track.tabIndex)).toBeLessThan(0);
    // The focus on a control of the player: ↓ is the list's, the next older row.
    await embedded.locator('[data-boxes-button]').focus();
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => query(page).get('ev')).toBe(all[1].id);
    await showsEvent(embedded, all[1]);
    await policy.settle();
    await policy('embedded track');
  });

  test('X and the other Events keys do nothing while the Cameras menu is open', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('p');
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await page.keyboard.press('c');
    await expect(page.locator('[data-cameras-menu]')).toBeVisible();
    for (const key of ['x', 'v', 'a', 'p']) await page.keyboard.press(key);
    await expect(page.locator('[data-cameras-menu]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-cameras-menu]')).toHaveCount(0);
    expect(query(page).get('classes')).toBe('person');
    await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');
    // Closed, X is the screen's again.
    await page.keyboard.press('x');
    await expect.poll(() => query(page).has('classes')).toBe(false);
    await policy('X behind the menu');
  });

  test('the Cameras menu that goes when the layout turns phone stops holding the keys at once, and the phone sheet that goes when it turns wide holds Esc no more', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('p');
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await page.keyboard.press('c');
    await expect(page.locator('[data-cameras-menu]')).toBeVisible();
    // Narrowed to a phone, the menu is gone: X is the screen's again, and C opens the sheet.
    await resize(page, 390, 844);
    await expect(page.locator('[data-cameras-menu]')).toHaveCount(0);
    await page.keyboard.press('x');
    await expect.poll(() => query(page).has('classes')).toBe(false);
    await page.keyboard.press('c');
    await expect(page.locator('[data-filter-sheet]')).toBeVisible();
    // Widened with the sheet open, the sheet is gone: Esc closes the player, never a sheet no longer shown.
    await page.setViewportSize({ width: 1440, height: 900 });
    await expect(page.locator('[data-filter-sheet]')).toHaveCount(0);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowDown');
    await expect(page.locator('[data-player-headline]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-player-headline]')).toHaveCount(0);
    // Narrowed again, the sheet does not come back by itself.
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.locator('[data-events-scroll]')).toBeVisible();
    await expect(page.locator('[data-filter-sheet]')).toHaveCount(0);
    await policy('menus across a resize');
  });

  test('Tab and Shift+Tab stay in the open Cameras menu on a wide screen', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('c');
    const menu = page.locator('[data-cameras-menu]');
    await expect(menu).toBeVisible();
    const inMenu = () => page.evaluate(() => document.activeElement?.closest('[data-filter-panel]') != null);
    await expect.poll(inMenu).toBe(true);
    const items = await page.locator('[data-filter-panel] button').count();
    for (let i = 0; i < items + 2; i++) {
      await page.keyboard.press('Tab');
      expect(await inMenu(), `Tab ${i + 1}`).toBe(true);
    }
    for (let i = 0; i < items + 2; i++) {
      await page.keyboard.press('Shift+Tab');
      expect(await inMenu(), `Shift+Tab ${i + 1}`).toBe(true);
    }
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(page.locator('[data-open-filters]')).toBeFocused();
    await policy('Tab in the Cameras menu');
  });

  test('↑ and ↓ move through the Cameras checklist’s rows, in the menu and in the phone sheet, as in every menu', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const option = () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.closest<HTMLElement>('[data-camera-option]')?.dataset.cameraOption ?? null);
    const options = async (within: string) => page.locator(`${within} [data-camera-option]`).evaluateAll((items) => items.map((item) => (item as HTMLElement).dataset.cameraOption!));
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('c');
    await expect(page.locator('[data-cameras-menu]')).toBeVisible();
    const wide = await options('[data-cameras-menu]');
    await expect.poll(option).toBe(wide[0]);
    await page.keyboard.press('ArrowDown');
    await expect.poll(option).toBe(wide[1]);
    await page.keyboard.press('ArrowUp');
    await expect.poll(option).toBe(wide[0]);
    // Round from the first to the last.
    await page.keyboard.press('ArrowUp');
    await expect.poll(option).toBe(wide[wide.length - 1]);
    // No row was picked by them.
    expect(query(page).has('ev')).toBe(false);
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-cameras-menu]')).toHaveCount(0);

    // The phone layout in place, so C opens the sheet.
    await resize(page, 390, 844);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('c');
    await expect(page.locator('[data-filter-sheet]')).toBeVisible();
    const narrow = await options('[data-filter-sheet]');
    await page.locator(`[data-filter-sheet] [data-camera-option="${narrow[0]}"]`).focus();
    await page.keyboard.press('ArrowDown');
    await expect.poll(option).toBe(narrow[1]);
    await page.keyboard.press('ArrowUp');
    await expect.poll(option).toBe(narrow[0]);
    await page.keyboard.press('Escape');
    await policy('checklist arrows');
  });

  test('the phone Filters sheet holds the letter keys with the focus on the document too', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('p');
    await expect.poll(() => query(page).get('classes')).toBe('person');
    await page.keyboard.press('c');
    const sheet = page.locator('[data-filter-sheet]');
    await expect(sheet).toBeVisible();
    // The focus falls back to the document while the sheet is open.
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true);
    for (const key of ['x', 'v', 'a', 'p', 'c']) await page.keyboard.press(key);
    await expect(sheet).toBeVisible();
    expect(query(page).get('classes')).toBe('person');
    // Esc is still the sheet's.
    await page.keyboard.press('Escape');
    await expect(sheet).toHaveCount(0);
    await policy('keys under the sheet');
  });

  test('nothing of one sign-in shows after another: the event in the address is asked for again, and refused', async ({ context, page }) => {
    test.setTimeout(90_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page, [/\b(401|404)\b/]);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await rows(page).first().click();
    await expect(page.locator('[data-player-headline]')).toBeVisible();
    await showsEvent(page.locator('[data-events-player] [data-camera-screen]'), all[0]);
    await policy.settle();

    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'No cameras', grants: [] });
    const sheet = await endSession(page, fixture);
    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation(viewer));
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);

    // The viewer may not play that camera: the event is asked for again under their session and refused.
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'missing', { timeout: 15_000 });
    await expect(page.locator('[data-player-headline]')).toHaveCount(0);
    await expect(page.locator('[data-events-player] [data-camera-screen]')).toHaveCount(0);
    await expect(rows(page)).toHaveCount(0);
    await policy('signed in as someone else');
  });

  test('a newer pick wins over a camera link still being looked up', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const [newer, older] = ofA;
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    await page.route(`**/v0/incidents/${older.id}`, async (route) => {
      await held;
      await route.fallback();
    });
    await page.goto(`${fixture.origin}/camera/${camA}?ev=${older.id}&panel=1&events=1`);
    const listRow = page.locator(`[data-events-list] [data-event-row="${newer.id}"]`);
    await expect(listRow).toBeVisible({ timeout: 15_000 });
    // Picked while the camera is still starting: what it started may go before it opens, on purpose.
    await policy.teardown(async () => {
      await listRow.click();
      await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null).toBe(newer.id);
    }, page.locator('main [data-camera-screen]'));
    await expect.poll(() => query(page).get('ev')).toBe(newer.id);
    release();
    // The held reply lands (or is never asked for) and changes nothing.
    await page.waitForTimeout(1_500);
    expect((await cameraReadout(page))?.events.selectedEventId).toBe(newer.id);
    expect(query(page).get('ev')).toBe(newer.id);
    await page.unroute(`**/v0/incidents/${older.id}`);
    await policy('a newer pick');
  });

  test('a reply still on its way when history moves back is dropped: the event in the address stays', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const [first, second] = ofA;
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let asked = false;
    await page.route(`**/v0/incidents/${second.id}`, async (route) => {
      asked = true;
      await held;
      await route.fallback();
    });
    // Another entry of this camera's, for an event whose lookup is held, then Back.
    const moveTo = (address: string) => page.evaluate((to) => {
      history.pushState(null, '', to);
      dispatchEvent(new PopStateEvent('popstate'));
    }, address);
    await page.goto(`${fixture.origin}/camera/${camA}?ev=${first.id}&panel=1&events=1`);
    await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null, { timeout: 15_000 }).toBe(first.id);
    await showsEvent(page.locator('main [data-camera-screen]'), first);
    await policy.settle();
    await moveTo(`/camera/${camA}?ev=${second.id}&panel=1&events=1`);
    await expect.poll(() => asked).toBe(true);
    await page.goBack();
    await expect.poll(() => query(page).get('ev')).toBe(first.id);
    release();
    await page.waitForTimeout(1_500);
    expect((await cameraReadout(page))?.events.selectedEventId).toBe(first.id);
    expect(query(page).get('ev')).toBe(first.id);

    // The same back to an address with no event: nothing is picked when the reply lands.
    let releaseAgain!: () => void;
    const heldAgain = new Promise<void>((done) => { releaseAgain = done; });
    asked = false;
    await page.unroute(`**/v0/incidents/${second.id}`);
    await page.route(`**/v0/incidents/${second.id}`, async (route) => {
      asked = true;
      await heldAgain;
      await route.fallback();
    });
    await policy.settle();
    await page.goto(`${fixture.origin}/camera/${camA}?panel=1&events=1`);
    await expect(page.locator('[data-events-list]')).toBeVisible({ timeout: 15_000 });
    await moveTo(`/camera/${camA}?ev=${second.id}&panel=1&events=1`);
    await expect.poll(() => asked).toBe(true);
    await page.goBack();
    await expect.poll(() => query(page).has('ev')).toBe(false);
    releaseAgain();
    await page.waitForTimeout(1_500);
    expect((await cameraReadout(page))?.events.selectedEventId ?? null).toBeNull();
    expect(query(page).has('ev')).toBe(false);
    await page.unroute(`**/v0/incidents/${second.id}`);
    await policy('history over a held reply');
  });

  test('a time link takes over from the event selected and one still being looked up: the address keeps t with no ev, and a reload opens at t', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const [first, second] = ofA;
    const camera = page.locator('main [data-camera-screen]');
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let asked = false;
    await page.route(`**/v0/incidents/${second.id}`, async (route) => {
      asked = true;
      await held;
      await route.fallback();
    });
    const moveTo = (address: string) => page.evaluate((to) => {
      history.pushState(null, '', to);
      dispatchEvent(new PopStateEvent('popstate'));
    }, address);
    await page.goto(`${fixture.origin}/camera/${camA}?ev=${first.id}&panel=1&events=1`);
    await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null, { timeout: 15_000 }).toBe(first.id);
    await showsEvent(camera, first);
    await policy.settle();
    // Another of this camera's events, its lookup held, then a time link.
    await moveTo(`/camera/${camA}?ev=${second.id}&panel=1&events=1`);
    await expect.poll(() => asked).toBe(true);
    const at = first.end_us! + 1 * S;
    const opened = async () => {
      await expect(camera).toHaveAttribute('data-timeline', 'recorded', { timeout: 15_000 });
      await expect(camera).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      await expect.poll(async () => Math.abs(Number(await camera.getAttribute('data-picture-us')) - at) < 2 * S, { timeout: 15_000 }).toBe(true);
    };
    await moveTo(`/camera/${camA}?t=${at}&panel=1&events=1`);
    await opened();
    await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null).toBeNull();
    expect(query(page).get('t')).toBe(String(at));
    expect(query(page).has('ev')).toBe(false);
    release();
    await page.waitForTimeout(1_500);
    expect(query(page).get('t')).toBe(String(at));
    expect(query(page).has('ev')).toBe(false);
    expect((await cameraReadout(page))?.events.selectedEventId ?? null).toBeNull();
    await page.unroute(`**/v0/incidents/${second.id}`);
    // A reload opens at the time, not at an event.
    await policy.settle();
    await page.reload();
    await opened();
    expect(query(page).get('t')).toBe(String(at));
    expect(query(page).has('ev')).toBe(false);
    await policy('a time link over a selected event');
  });

  test('a camera link whose lookup fails for a moment is asked again and opens', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page, [/\b503\b/]);
    const target = ofA[1];
    let failures = 0;
    await page.route(`**/v0/incidents/${target.id}`, async (route) => {
      if (failures++ === 0) {
        await route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Try again.' }) });
      } else {
        await route.fallback();
      }
    });
    await page.goto(`${fixture.origin}/camera/${camA}?ev=${target.id}&panel=1&events=1`);
    await expect.poll(async () => (await cameraReadout(page))?.events.selectedEventId ?? null, { timeout: 15_000 }).toBe(target.id);
    expect(failures).toBeGreaterThanOrEqual(2);
    expect(query(page).get('ev')).toBe(target.id);
    await page.unroute(`**/v0/incidents/${target.id}`);
    await policy('a lookup that failed once');
  });

  test('the phone filter sheet keeps keyboard focus inside it and gives it back on close', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const button = page.locator('[data-open-filters]');
    await button.focus();
    await page.keyboard.press('Enter');
    const sheet = page.locator('[data-filter-sheet]');
    await expect(sheet).toBeVisible();
    const inSheet = () => page.evaluate(() => document.activeElement?.closest('[data-filter-sheet]') != null);
    await expect.poll(inSheet).toBe(true);
    for (let i = 0; i < 12; i++) {
      await page.keyboard.press('Tab');
      expect(await inSheet(), `Tab ${i + 1}`).toBe(true);
    }
    for (let i = 0; i < 12; i++) {
      await page.keyboard.press('Shift+Tab');
      expect(await inSheet(), `Shift+Tab ${i + 1}`).toBe(true);
    }
    // Everything behind the sheet is inert.
    expect(await page.evaluate(() => document.querySelector('[data-events-scroll]')?.closest('[inert]') != null)).toBe(true);
    expect(await page.evaluate(() => document.querySelector('[data-events-tab]')?.closest('[inert]') != null)).toBe(true);
    await page.keyboard.press('Escape');
    await expect(sheet).toHaveCount(0);
    await expect(button).toBeFocused();
    expect(await page.evaluate(() => document.querySelector('[inert]') === null)).toBe(true);

    // Opened with the pointer while the list has focus (WebKit leaves a clicked button unfocused): focus still goes back to Filters.
    await page.locator('[data-events-scroll]').evaluate((list) => { (list as HTMLElement).tabIndex = -1; (list as HTMLElement).focus(); });
    await button.click();
    await expect(sheet).toBeVisible();
    await expect.poll(inSheet).toBe(true);
    await page.keyboard.press('Escape');
    await expect(sheet).toHaveCount(0);
    await expect(button).toBeFocused();
    await policy('the filter sheet');
  });

  test('Back from a phone row returns to the list where it was scrolled', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 420 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const list = page.locator('[data-events-scroll]');
    await list.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    const scrolled = await list.evaluate((el) => el.scrollTop);
    expect(scrolled).toBeGreaterThan(20);
    await rows(page).last().click();
    await expect(page).toHaveURL(new RegExp(`/camera/[^?]+\\?ev=`));
    await showsEvent(page.locator('main [data-camera-screen]'), all[all.length - 1]);
    await policy.settle();
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/events`);
    await settled(page, all.length);
    await expect.poll(() => list.evaluate((el) => el.scrollTop)).toBe(scrolled);
    await policy('back to the scrolled list');
  });

  test('a reload of the camera opened from a scrolled list keeps the list’s place for Back to Events', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 420 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);
    const list = page.locator('[data-events-scroll]');
    await list.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    const scrolled = await list.evaluate((el) => el.scrollTop);
    expect(scrolled).toBeGreaterThan(20);
    await rows(page).last().click();
    await expect(page).toHaveURL(new RegExp(`/camera/[^?]+\\?ev=`));
    const camera = page.locator('[data-camera-screen]');
    await expect(camera).not.toHaveAttribute('data-picture-us', '', { timeout: 15_000 });
    await policy.settle();
    await page.reload();
    await expect(camera).not.toHaveAttribute('data-picture-us', '', { timeout: 15_000 });
    await expect(camera.locator('a.back')).toHaveAttribute('aria-label', 'Back to Events');
    await policy.settle();
    await camera.locator('a.back').click();
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);
    // Scrolled to the end: a page loaded again may round the end a pixel differently (WebKit).
    await expect.poll(async () => Math.abs((await list.evaluate((el) => el.scrollTop)) - scrolled), { timeout: 15_000 }).toBeLessThanOrEqual(1);
    await policy('a reload of the camera');
  });

  test('the camera checklist stops counting when Events goes, and when a layout change hides it', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    // Every count request's signal, kept by the page. The checklist's are the ones with the classes and no camera
    // (the strip names the camera; the Events tab's count names no class).
    await page.addInitScript(() => {
      const w = window as Window & { __daysAsks?: { url: string; signal: AbortSignal | null }[] };
      const asks: { url: string; signal: AbortSignal | null }[] = (w.__daysAsks = []);
      const send = window.fetch.bind(window);
      window.fetch = (input, init) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        if (url.includes('/v0/activity/days')) asks.push({ url, signal: init?.signal ?? null });
        return send(input, init);
      };
    });
    const isChecklist = (url: string) => url.includes('/v0/activity/days') && url.includes('classes=') && !url.includes('cameras=');
    const checklistAsks = () => page.evaluate(() => {
      const w = window as Window & { __daysAsks?: { url: string; signal: AbortSignal | null }[] };
      return (w.__daysAsks ?? []).filter((ask) => ask.url.includes('classes=') && !ask.url.includes('cameras='))
        .map((ask) => ({ aborted: ask.signal?.aborted ?? false }));
    });
    await page.route((url) => isChecklist(url.href), () => { /* held: never answered */ });
    const address = `${fixture.origin}/events?classes=person&cams=${camA}`;

    await page.goto(address);
    await settled(page);
    await page.locator('[data-open-filters]').click();
    await expect.poll(async () => (await checklistAsks()).length).toBeGreaterThan(0);
    expect((await checklistAsks()).every((ask) => !ask.aborted)).toBe(true);
    // Leaving Events within the page (the grid's tab): the held request is let go.
    await page.locator('a.tab[href="/"]').click();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await expect.poll(async () => (await checklistAsks()).every((ask) => ask.aborted)).toBe(true);

    // The checklist hidden by a change to the phone layout: the same.
    await page.goto(address);
    await settled(page);
    await page.locator('[data-open-filters]').click();
    await expect.poll(async () => (await checklistAsks()).length).toBeGreaterThan(0);
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.locator('[data-open-filters]')).toBeVisible();
    await expect.poll(async () => (await checklistAsks()).every((ask) => ask.aborted)).toBe(true);
    await page.unrouteAll({ behavior: 'ignoreErrors' });
    await policy('the checklist after Events');
  });

  test('the events page keeps its title while an event plays, and has a level-one heading', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await expect(page).toHaveTitle('Events · Spywake');
    await expect(page.getByRole('heading', { level: 1, name: 'Events' })).toHaveCount(1);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    await rows(page).first().click();
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    await expect(page).toHaveTitle('Events · Spywake');
    await showsEvent(embedded, all[0]);
    await policy.settle();
    await rows(page).nth(1).click();
    await expect(page).toHaveTitle('Events · Spywake');
    await showsEvent(embedded, all[1]);
    await policy.settle();
    await page.locator('[data-close-player]').click();
    await expect(page).toHaveTitle('Events · Spywake');
    // The embedded camera brings no heading of its own: one level-one heading on the page.
    await rows(page).first().click();
    await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1);
    await policy('the title');
  });

  test('an ordinary page has no thumbnail hook, and ending the session closes every thumbnail', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page, [/\b401\b/], false);
    await countClosedBitmaps(page);
    await page.goto(`${fixture.origin}/events`);
    const withSnapshots = all.filter((item) => item.snapshot).length;
    await expect(rows(page)).toHaveCount(all.length, { timeout: 15_000 });
    await expect.poll(() => rows(page).locator('[data-thumb="shown"]').count(), { timeout: 15_000 }).toBe(withSnapshots);
    expect(await page.evaluate(() => {
      const w = window as TestWindow;
      return { diagnostics: w.swDiagnostics ?? null, thumbs: typeof w.swThumbs, browser: typeof w.swEventsBrowser };
    })).toEqual({ diagnostics: null, thumbs: 'undefined', browser: 'undefined' });
    expect(await page.evaluate(() => (window as TestWindow).__closedBitmaps)).toBe(0);
    await endSession(page, fixture);
    await expect.poll(() => page.evaluate(() => (window as TestWindow).__closedBitmaps), { timeout: 10_000 }).toBeGreaterThanOrEqual(withSnapshots);
    await policy('session ended');
  });

  test('thumbnails are drawn again at the size the layout gives them', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const item = all.find((each) => each.snapshot)!;
    const canvas = page.locator(`[data-event-row="${item.id}"] [data-thumb] canvas`);
    await expect(page.locator(`[data-event-row="${item.id}"] [data-thumb]`)).toHaveAttribute('data-thumb', 'shown', { timeout: 15_000 });
    const ratio = await page.evaluate(() => window.devicePixelRatio);
    expect(await canvas.evaluate((el: HTMLCanvasElement) => el.width)).toBe(Math.round(88 * ratio));
    expect(await canvas.evaluate((el: HTMLCanvasElement) => el.height)).toBe(Math.round(50 * ratio));
    await canvas.evaluate((el) => { el.parentElement!.style.width = '132px'; el.parentElement!.style.height = '75px'; });
    await expect.poll(() => canvas.evaluate((el: HTMLCanvasElement) => [el.width, el.height])).toEqual([Math.round(132 * ratio), Math.round(75 * ratio)]);
    await policy('resized');
  });

  test('rows within 240 px below the list’s edge load their thumbnails before they are scrolled to', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 420 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    const hidden = await page.evaluate(() => {
      const list = document.querySelector('[data-events-scroll]')!.getBoundingClientRect();
      return [...document.querySelectorAll('[data-events-browser] [data-event-row]')]
        .filter((row) => row.getBoundingClientRect().top >= list.bottom && row.getBoundingClientRect().top < list.bottom + 240)
        .map((row) => row.getAttribute('data-event-row'));
    });
    // At least one of them has a picture to load, or the test would prove nothing.
    const withPicture = hidden.filter((id) => all.find((item) => item.id === id)?.snapshot);
    expect(withPicture.length).toBeGreaterThan(0);
    for (const id of withPicture) {
      await expect(page.locator(`[data-event-row="${id}"] [data-thumb]`)).toHaveAttribute('data-thumb', 'shown', { timeout: 10_000 });
    }
    await policy('below the edge');
  });

  test('the camera’s back arrow and Esc return to Events when it was opened from there', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    const camera = page.locator('main [data-camera-screen]');
    await page.goto(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);
    await rows(page).first().click();
    await expect(page).toHaveURL(new RegExp(`/camera/${all[0].camera_id}\\?ev=`));
    await expect(page.locator('[data-camera-screen] a.back')).toHaveAttribute('aria-label', 'Back to Events');
    await showsEvent(camera, all[0]);
    await policy.settle();
    await page.locator('[data-camera-screen] a.back').click();
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);

    await rows(page).first().click();
    await expect(page).toHaveURL(new RegExp(`/camera/${all[0].camera_id}\\?ev=`));
    await expect(page.locator('[data-camera-screen]')).toBeVisible();
    await showsEvent(camera, all[0]);
    await policy.settle();
    await page.keyboard.press('Escape');
    await expect.poll(() => query(page).has('panel')).toBe(false);
    await policy.settle();
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=person`);
    await settled(page, all.length);

    // Opened any other way, back goes to the grid as before.
    await page.goto(`${fixture.origin}/camera/${camA}`);
    await expect(page.locator('[data-camera-screen] a.back')).toHaveAttribute('aria-label', 'Back to the grid');
    await expect(camera).toHaveAttribute('data-state', 'live', { timeout: 20_000 });
    await policy.settle();
    await page.locator('[data-camera-screen] a.back').click();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await policy('back to Events');
  });

  test('an embedded camera that isn’t on this server shows no heading of its own and no link out of Events', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const event = ofA[0];
    // The event, as the lookup sees it, on a camera this server does not have: the embedded camera is missing.
    await page.route(`**/v0/incidents/${event.id}`, async (route) => {
      const reply = await route.fetch();
      await route.fulfill({ response: reply, json: { ...(await reply.json()), camera_id: randomUUID() } });
    });
    // Another camera's list, so the event is not a row and is opened from the address.
    await page.goto(`${fixture.origin}/events?cams=${camB}&ev=${event.id}`);
    const player = page.locator('[data-events-player]');
    await expect(player).toHaveAttribute('data-events-player', 'playing', { timeout: 15_000 });
    const embedded = player.locator('[data-camera-screen]');
    await expect(embedded).toHaveAttribute('data-state', 'missing');
    await expect(embedded).toContainText('This camera isn’t on this server');
    await expect(player.locator('h1')).toHaveCount(0);
    // Nothing in the embedded camera leaves the page (the player's own Open camera link is the browser's).
    await expect(embedded.locator('a')).toHaveCount(0);
    await expect(page.locator('h1')).toHaveText(['Events']);
    expect(new URL(page.url()).pathname).toBe('/events');
    await page.unroute(`**/v0/incidents/${event.id}`);
    await policy('an embedded missing camera');
  });

  test('a disabled camera: the "Disabled cameras" group, the chip on its rows, the player’s note with its snapshot, and its link shows the disabled page', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    try {
      await fixture.setCameraState(camA, 'disabled');
      await page.goto(`${fixture.origin}/events`);
      await settled(page, all.length);
      // Its rows stay, with the chip after the camera's name; the other camera's have none.
      for (const event of ofA) {
        const row = page.locator(`[data-events-browser] [data-event-row="${event.id}"]`);
        await expect(row.locator('[data-row-disabled]')).toHaveText('Disabled');
        await expect(row).toHaveAttribute('data-camera-disabled', 'true');
      }
      for (const event of ofB) await expect(page.locator(`[data-event-row="${event.id}"] [data-row-disabled]`)).toHaveCount(0);
      // The player: the snapshot and the note, no Save and no Open camera.
      await page.locator(`[data-events-browser] [data-event-row="${ofA[0].id}"]`).click();
      const player = page.locator('[data-events-player]');
      await expect(player).toHaveAttribute('data-events-player', 'disabled');
      await expect(player.locator('[data-player-disabled]')).toContainText('Camera 1 is disabled, so this event’s footage can’t be played.');
      await expect(player.locator('[data-player-make-active]')).toHaveText('Make it active in Settings');
      await expect(player.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', /^(picture|no-picture)$/, { timeout: 15_000 });
      await expect(player.locator('[data-camera-screen]')).toHaveCount(0);
      // The checklist: its own group, after the current cameras.
      await page.locator('[data-open-filters]').click();
      const menu = page.locator('[data-cameras-menu]');
      await expect(menu.locator('[data-disabled-cameras]')).toContainText('Disabled cameras');
      await expect(menu.locator(`[data-disabled-cameras] [data-camera-option="${camA}"]`)).toHaveCount(1);
      await expect(menu.locator(`[data-disabled-cameras] [data-camera-option="${camB}"]`)).toHaveCount(0);
      await page.keyboard.press('Escape');
      // Active again while the event is selected: the player plays it, from the time it held.
      await fixture.setCameraState(camA, 'active');
      await expect(player).toHaveAttribute('data-events-player', 'playing', { timeout: 15_000 });
      await showsEvent(player.locator('[data-camera-screen]'), ofA[0]);
      await expect(page.locator(`[data-event-row="${ofA[0].id}"] [data-row-disabled]`)).toHaveCount(0);
      // Paused in it, then disabled and active again: the player is back at the same picture, still paused.
      const embedded = player.locator('[data-camera-screen]');
      const pictureUs = async () => Number(await embedded.getAttribute('data-picture-us'));
      await expect(embedded).toHaveAttribute('data-playback', 'playing', { timeout: 20_000 });
      await expect.poll(pictureUs, { timeout: 20_000 }).toBeGreaterThan(ofA[0].start_us + S / 2);
      await player.locator('[data-play="pause"]').click();
      await expect(embedded).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
      const held = await pictureUs();
      await fixture.setCameraState(camA, 'disabled');
      await expect(player).toHaveAttribute('data-events-player', 'disabled', { timeout: 15_000 });
      await fixture.setCameraState(camA, 'active');
      await expect(player).toHaveAttribute('data-events-player', 'playing', { timeout: 15_000 });
      await expect(embedded).toHaveAttribute('data-selected-event', ofA[0].id, { timeout: 20_000 });
      await expect(embedded).toHaveAttribute('data-playback', 'paused', { timeout: 20_000 });
      await expect.poll(pictureUs, { timeout: 20_000 }).toBe(held);
      await page.waitForTimeout(1_500);
      await expect(embedded).toHaveAttribute('data-playback', 'paused');
      expect(await pictureUs()).toBe(held);
      await fixture.setCameraState(camA, 'disabled');
      // A link to it shows the disabled page.
      await page.goto(`${fixture.origin}/camera/${camA}`);
      await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 is disabled', { timeout: 15_000 });
      await expect(page.locator('canvas')).toHaveCount(0);
      await policy('a disabled camera');
    } finally {
      await fixture.setCameraState(camA, 'active');
    }
  });

  test('the embedded player keeps its zoom slider, stream chip and Boxes button at 1024×900 and 1440×900', async ({ browser }) => {
    for (const viewport of [{ width: 1024, height: 900 }, { width: 1440, height: 900 }]) {
      const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport });
      try {
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([admin]);
        const page = await context.newPage();
        const policy = await watch(page);
        await page.goto(`${fixture.origin}/events`);
        await settled(page, all.length);
        await rows(page).first().click();
        const embedded = page.locator('[data-events-player] [data-camera-screen]');
        await expect(embedded).toBeVisible({ timeout: 15_000 });
        await expect(embedded).toHaveAttribute('data-phone-portrait', 'false');
        // Zoom slider row stays visible on the embedded dock; stream chip and Boxes stay in the overlay.
        await expect(embedded.locator('[data-dock-zoom]')).toBeVisible();
        await expect(embedded.locator('[data-zoom-slider]')).toBeVisible();
        await expect(embedded.locator('header.overlay [data-stream-chip]')).toBeVisible();
        await expect(embedded.locator('header.overlay [data-boxes-button]')).toBeVisible();
        await expect(embedded.locator('[data-dock-zoom] [data-span-button]')).toBeVisible();
        await policy.settle();
        await policy(`embedded player at ${viewport.width}×${viewport.height}`);
      } finally {
        await context.close();
      }
    }
  });

  test('shows camera-reported events in the Events browser with camera_kind titles and no thumbnail', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const earliest = Math.min(now, ...ofA.map((item) => item.activity_start_us));
    const base = earliest - 600 * S;
    const cases = [
      ['person', 'Person (camera)'],
      ['line_crossing', 'Line crossing (camera)'],
      ['motion', 'Motion (camera)'],
      ['intrusion', 'Intrusion (camera)'],
      ['vehicle', 'Vehicle (camera)'],
    ] as const;
    const camIncidents: IncidentItem[] = cases.map(([camera_kind], i) => ({
      id: randomUUID(),
      camera_id: camA,
      kind: 'camera',
      camera_kind,
      topic: `topic/${camera_kind}`,
      classes: [],
      track_ids: [],
      zone_ids: [],
      snapshot: null,
      start_us: base + i * 90 * S,
      end_us: base + i * 90 * S + 15 * S,
      activity_start_us: base + i * 90 * S,
      activity_end_us: base + i * 90 * S + 15 * S,
    }));
    const seenKinds = new Set<string>();
    await page.route('**/v0/incidents?*', async (route) => {
      const url = new URL(route.request().url());
      const kinds = url.searchParams.get('kinds') ?? '';
      seenKinds.add(kinds);
      const response = await route.fetch();
      const body = await response.json() as IncidentPage;
      if (kinds.split(',').includes('camera')) {
        const start = Number(url.searchParams.get('start_us') ?? '-Infinity');
        const end = Number(url.searchParams.get('end_us') ?? 'Infinity');
        const matching = camIncidents.filter((item) => (item.end_us ?? item.start_us) > start && item.start_us < end);
        body.items = [...body.items, ...matching].sort((a, b) => b.start_us - a.start_us);
      }
      await route.fulfill({ response, json: body });
    });

    await page.goto(`${fixture.origin}/events`);
    await expect.poll(() => seenKinds.has('camera,left_object,object,object_removed'), { timeout: 15_000 }).toBe(true);
    for (const [idx, [, label]] of cases.entries()) {
      const row = page.locator(`[data-events-browser] [data-event-row="${camIncidents[idx].id}"]`);
      await expect(row).toBeVisible({ timeout: 15_000 });
      await expect(row.locator('[data-row-headline]')).toHaveText(label);
      await expect(row.locator('[data-thumb]')).toHaveAttribute('data-thumb', 'none');
      await expect(row.locator('[data-class-glyph]')).toHaveAttribute('data-class-glyph', 'camera');
    }
    await policy('camera-reported events in browser');
  });

  // This removes the second camera: it runs last.
  test('a removed camera’s rows leave the open list at once, the sweep held; the all-cameras query changes, and the camera is no longer offered', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await settled(page, all.length);
    await expect(page.locator(`[data-events-browser] [data-event-row="${ofB[0].id}"]`)).toBeVisible();
    const before = await browserReadout(page) as BrowserReadout & { filter: { removed?: string[] } };
    expect(before.filter.removed ?? []).toEqual([]);
    const counts: string[] = [];
    page.on('request', (request) => { if (new URL(request.url()).pathname === '/v0/activity/days') counts.push(request.url()); });
    // The analysis sweep is held, so its rows are still in the store: only the client can drop them.
    const hold = fixture.holdSweep();
    try {
      const held = hold.incidents(camB);
      expect(held).toBeGreaterThanOrEqual(ofB.length);
      await fixture.removeCamera(fixture.cameras.findIndex((camera) => camera.id === camB));
      for (const event of ofB) await expect(page.locator(`[data-events-browser] [data-event-row="${event.id}"]`)).toHaveCount(0, { timeout: 10_000 });
      await settled(page, ofA.length);
      // The all-cameras query changed with the catalog: the counts are asked for again.
      const after = await browserReadout(page) as BrowserReadout & { filter: { removed?: string[] } };
      expect(after.filter.removed).toEqual([camB]);
      await expect.poll(() => counts.length, { timeout: 10_000 }).toBeGreaterThan(0);
      // Still held: the store has every row it had, the list none of them.
      expect(hold.incidents(camB)).toBe(held);
      await page.locator('[data-open-filters]').click();
      const menu = page.locator('[data-cameras-menu]');
      await expect(menu.locator(`[data-camera-option="${camA}"]`)).toHaveCount(1);
      await expect(menu.locator(`[data-camera-option="${camB}"]`)).toHaveCount(0);
      await expect(menu).not.toContainText('Removed cameras');
      await page.keyboard.press('Escape');
    } finally {
      hold.release();
    }
    // The next load has none of them either; a link to it shows the page for a camera not on this server.
    await page.reload();
    await settled(page, ofA.length);
    await page.goto(`${fixture.origin}/camera/${camB}`);
    await expect(page.getByRole('heading', { level: 1, name: 'This camera isn’t on this server' })).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('canvas')).toHaveCount(0);
    await policy('a removed camera');
  });

  test('Events browser requests and shows left_object with crop thumbnail and zone name, leaving it out under People', async ({ context, page }) => {
    test.setTimeout(150_000);
    const parcelZoneId = randomUUID();
    await fixture.api('PUT', `/zones/${parcelZoneId}`, {
      camera_id: camA,
      name: 'Parcel zone',
      polygon: [{ x: 0.1, y: 0.1 }, { x: 0.9, y: 0.1 }, { x: 0.9, y: 0.9 }, { x: 0.1, y: 0.9 }],
      classes: [],
      left_objects: true,
    }, { 'If-None-Match': '*' });

    await new Promise((r) => setTimeout(r, 3_000));
    const tAppear = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([
      { from_us: tAppear, to_us: tAppear + 2 * S, from: [0.13, 0.30, 0.12, 0.16], to: [0.13, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
      { from_us: tAppear + 2 * S, to_us: tAppear + 300 * S, from: [0.25, 0.30, 0.12, 0.16], to: [0.25, 0.30, 0.12, 0.16], confidence: 0.0, class: 1 },
    ]);

    let leftItem!: IncidentItem;
    await expect.poll(async () => {
      const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${camA}&kinds=left_object&order=desc&limit=10`);
      if (!res.value.items.length) return false;
      leftItem = res.value.items[0];
      return true;
    }, { timeout: 60_000, message: 'real left_object incident' }).toBe(true);
    expect(leftItem.snapshot?.subject?.widths.length).toBeGreaterThan(0);

    const kindsAsked: (string | null)[] = [];
    page.on('request', (req) => {
      const url = new URL(req.url());
      if (url.pathname === '/v0/incidents') kindsAsked.push(url.searchParams.get('kinds'));
    });

    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    const leftRow = page.locator(`[data-events-browser] [data-event-row="${leftItem.id}"]`);
    await expect(leftRow).toBeVisible({ timeout: 15_000 });
    expect(kindsAsked.some((k) => k?.includes('left_object') && k.includes('object_removed'))).toBe(true);
    await expect(leftRow.locator('[data-row-headline]')).toHaveText('Left object · Parcel zone');
    await expect(leftRow.locator('[data-row-tags]')).toHaveCount(0);
    await expect(leftRow.locator('[data-thumb-crop]')).toHaveAttribute('data-thumb-crop', 'subject');

    // People chip excludes left_object; toggling it off restores it.
    await page.keyboard.press('p');
    await expect(leftRow).toHaveCount(0, { timeout: 10_000 });
    await page.keyboard.press('p');
    await expect(leftRow).toBeVisible({ timeout: 10_000 });

    // Opening the left_object row in the embedded player draws its region box in full, and B hides it.
    await leftRow.click();
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    const probeRegion = async () => page.evaluate(async (id) => {
      const probe = await (window as TestWindow).swCameraProbe?.('recorded') ?? null;
      if (!probe || !probe.reference) return null;
      return probe.boxes.find((box) => box.identity === `region:${id}`) ?? null;
    }, leftItem.id);
    let drawn: Awaited<ReturnType<typeof probeRegion>> = null;
    await expect.poll(async () => {
      drawn = await probeRegion();
      return drawn !== null;
    }, { timeout: 20_000, message: 'embedded player draws left_object region box' }).toBe(true);
    expect(drawn!.colour).toEqual([176, 124, 198, 1]);
    expect(drawn!.dashed).toBe(false);
    expect(drawn!.alpha).toBe(1);
    expect(drawn!.label?.text).toBe('LEFT OBJECT');
    expect(drawn!.ink.length).toBeGreaterThan(0);
    expect(drawn!.ink.every(Boolean)).toBe(true);
    expect(drawn!.labelInk).toBe(true);
    await page.keyboard.press('b');
    await expect.poll(probeRegion, { timeout: 10_000 }).toBeNull();
    await page.keyboard.press('b');
    await expect.poll(async () => (await probeRegion())?.label?.text ?? null, { timeout: 10_000 }).toBe('LEFT OBJECT');

    await fixture.scriptAnalysis([]);
    await policy('left and removed events browser');
  });

  test('Vehicles holds every kind of vehicle and riders, each event once, and says the kinds beside the count', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    // Three days back, where the fixture made nothing: around noon, two minutes apart so none are grouped.
    const tile = page.locator('[data-day-strip] .days [data-day]').nth(3);
    const day = (await tile.getAttribute('data-day'))!;
    const noon = (await fixture.api<ActivityDays>('GET', `/activity/days?from=${day}&to=${day}`)).value.days[0].start_us + 43_200 * S;
    [[201], [201, 205], [101], [102, 203], [204, 1], [1], [302]].forEach((classes, i) => fixture.copyIncidentAt(ofA[0].id, noon + i * 120 * S, classes));
    const kinds = '2 cars, 1 cyclist, 1 motorcyclist, 1 motorcycle, 1 bus, 1 truck';

    await page.goto(`${fixture.origin}/events?days=${day}`);
    await settled(page, 7);
    const chip = page.locator('[data-class-chip="vehicle"]');
    await expect(chip).toHaveAttribute('title', `Vehicles (V) · 5 vehicles: ${kinds}`);
    await expect(tile).toHaveAttribute('title', new RegExp(` · 5 vehicles: ${kinds} · `));
    await expect(page.locator('[data-vehicle-types]')).toHaveCount(0);

    await chip.click();
    await settled(page, 5);
    await expect(tile).toHaveAttribute('data-count', '5');
    await expect(page.locator('[data-events-summary]')).toHaveText(/^5 · vehicles · All cameras · /);
    await expect(page.locator('[data-vehicle-types]')).toHaveText(kinds);
    await page.locator('[data-open-filters]').click();
    await expect(page.locator(`[data-camera-option="${camA}"] [data-camera-count]`)).toHaveText('5');
    await page.keyboard.press('Escape');

    // People holds the riders too, and gives no Vehicles figure: it knows only the vehicles that came with people.
    await page.goto(`${fixture.origin}/events?days=${day}&classes=person`);
    await settled(page, 4);
    await expect(chip).toHaveAttribute('title', 'Vehicles (V)');
    await expect(page.locator('[data-vehicle-types]')).toHaveCount(0);
    await policy('the kinds behind Vehicles');
  });
});
