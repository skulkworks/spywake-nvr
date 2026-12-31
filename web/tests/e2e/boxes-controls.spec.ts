import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { expect, test, type Browser, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// The live hold and the box controls, in Chrome and WebKit, against the fixture server with its test
// analysis and scripted boxes: the Boxes button and menu, B, the hold, and each chip beside the clock from the
// fixture's health and Timing. Every context goes through useLoopbackApp before its first page, and every browser is
// the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or
// attaches any picture, screenshot, video or canvas export, and no pixel of a video canvas is read: every assertion
// is on the DOM, the device record and the live view's own counters.

const SEC = 1_000_000;

async function stats(page: Page): Promise<LiveStats | null> {
  return page.evaluate(() => (window as Window & { swCameraPicture?: () => { stats: LiveStats | null } }).swCameraPicture?.().stats ?? null);
}

/** The device settings as stored, each under its own key (`sw.device.<name>`). */
async function device(page: Page): Promise<Record<string, unknown>> {
  return page.evaluate(() => Object.fromEntries(Object.keys(localStorage).filter((key) => key.startsWith('sw.device.'))
    .map((key) => [key.slice('sw.device.'.length), JSON.parse(localStorage.getItem(key)!) as unknown])));
}

/** A person walking back and forth across the picture for twenty minutes from `t0`, five seconds each way. */
function walking(t0: number): ScriptedBox[] {
  return Array.from({ length: 240 }, (_, i) => {
    const there = i % 2 === 0;
    return { from_us: t0 + i * 5 * SEC, to_us: t0 + (i + 1) * 5 * SEC - 1,
      from: [there ? 0.1 : 0.6, 0.4, 0.12, 0.3], to: [there ? 0.6 : 0.1, 0.4, 0.12, 0.3] };
  });
}

/** A context and page signed in, the overlay never fading (a test switch). */
async function open(browser: Browser, fixture: RecorderFixture, cookie: Cookie, path: string,
  device: { viewport: { width: number; height: number }; hasTouch?: boolean } = { viewport: { width: 1440, height: 900 } },
  before?: (page: Page) => Promise<void>) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, ...device });
  await useLoopbackApp(context, fixture.origin);
  await context.addCookies([cookie]);
  const page = await context.newPage();
  await before?.(page);
  await page.addInitScript(() => {
    (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 600_000;
  });
  await page.goto(fixture.origin + path);
  await expect.poll(async () => (await stats(page))?.drawn ?? 0, { timeout: 30_000, message: 'live pictures drawn' }).toBeGreaterThan(5);
  return { context, page };
}

const button = (page: Page) => page.locator('[data-boxes-button]');
const menu = (page: Page) => page.locator('[data-boxes-menu]');
const setting = (page: Page, name: string, value?: string) =>
  menu(page).locator(value ? `[data-boxes-setting="${name}"][value="${value}"]` : `[data-boxes-setting="${name}"]`);
/** Without detection the button stays, for how the picture fits and the camera text; its menu has nothing about boxes. */
async function noBoxesInMenu(page: Page) {
  await button(page).click();
  await expect(menu(page)).toBeVisible();
  await expect(menu(page).locator('legend')).toHaveText(['Picture W']);
  await expect(menu(page).locator('.switch-row .title')).toHaveText(['Show camera text']);
  await page.keyboard.press('Escape');
  await expect(menu(page)).toHaveCount(0);
}
const chip = (page: Page) => page.locator('[data-boxes-chip]');

/** Shows the page every camera's health as it is for a camera the server does not analyse. */
async function withoutDetection(page: Page) {
  const strip = <T>(message: T): T => JSON.parse(JSON.stringify(message), (_, value: unknown) => {
    const resource = value as { kind?: string; data?: { analysis?: unknown } } | null;
    return resource?.kind === 'health' && resource.data ? { ...resource, data: { ...resource.data, analysis: null } } : value;
  }) as T;
  await page.route('**/v0/snapshot*', async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: strip(await response.json() as unknown) });
  });
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    ws.connectToServer().onMessage((message) => ws.send(typeof message === 'string' ? JSON.stringify(strip(JSON.parse(message))) : message));
  });
}

test.describe('the box controls with analysis', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let cameraId: string;
  let startedUs: number;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    cookie = await fixture.sessionCookie();
    cameraId = fixture.cameras[0].id;
    startedUs = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis(walking(startedUs));
  });
  test.afterAll(async () => { await fixture?.close(); });

  /** Puts the camera's analysis overrides (`/cameras/{id}/analysis`), as read and replaced against its version. */
  async function analysis(value: Record<string, unknown>) {
    const path = `/cameras/${cameraId}/analysis`;
    const current = await fixture.api<unknown>('GET', path);
    await fixture.api('PUT', path, value, { 'If-Match': current.etag ?? '' });
  }
  async function analysisState() {
    const health = await fixture.api<{ value: { analysis?: { state: string } | null } }>('GET', `/cameras/${cameraId}/health`);
    return health.value.value.analysis?.state ?? null;
  }

  test('the Boxes button and menu: boxes off and on, the classes, the live hold, kept on this device', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    // A box drawn, and the picture held for it: Timing's period plus the delay, never past 0.4 s, reached by rising.
    await expect.poll(async () => (await stats(page))?.boxes.drawn ?? 0, { timeout: 30_000, message: 'a box drawn' }).toBe(1);
    await expect.poll(async () => (await stats(page))?.boxHold.targetUs ?? 0, { timeout: 10_000 }).toBeGreaterThan(100_000);
    const hold = (await stats(page))!.boxHold;
    expect(hold.targetUs).toBeLessThanOrEqual(400_000);
    await expect.poll(async () => { const h = (await stats(page))!.boxHold; return h.us === h.targetUs && h.us > 0; }, { timeout: 10_000, message: 'hold reached' }).toBe(true);
    expect((await stats(page))!.playoutDelayUs).toBeGreaterThanOrEqual(hold.targetUs - 20_000);
    await expect(chip(page)).toHaveCount(0);

    await expect(button(page)).toHaveAccessibleName('Boxes');
    await button(page).click();
    await expect(menu(page)).toBeVisible();
    await expect(button(page)).toHaveAttribute('aria-expanded', 'true');
    await expect(setting(page, 'boxes')).toBeFocused();
    await expect(menu(page).locator('[data-boxes-hold-words]')).toHaveText(/^Live is held 0\.\d+ s so boxes sit on the picture$/);

    // Off: no boxes on the pictures after it, and the hold falls to none.
    await setting(page, 'boxes').click();
    await expect(button(page)).toHaveAccessibleName('Boxes off');
    await expect.poll(() => device(page)).toMatchObject({ boxes: false });
    await expect.poll(async () => { const s = (await stats(page))!; return s.boxes.drawn === 0 && s.boxHold.targetUs === 0; }, { timeout: 5_000 }).toBe(true);
    await expect.poll(async () => (await stats(page))!.boxHold.us, { timeout: 10_000, message: 'hold falls to none' }).toBe(0);
    await setting(page, 'boxes').click();
    await expect(button(page)).toHaveAccessibleName('Boxes');
    await expect.poll(async () => (await stats(page))!.boxes.drawn, { timeout: 5_000 }).toBe(1);

    // A class off: its boxes go (the fixture's are people), and come back with it.
    await setting(page, 'boxesPeople').click();
    await expect.poll(() => device(page)).toMatchObject({ boxesPeople: false });
    await expect.poll(async () => (await stats(page))!.boxes.drawn, { timeout: 5_000 }).toBe(0);
    await setting(page, 'boxesPeople').click();
    await expect.poll(async () => (await stats(page))!.boxes.drawn, { timeout: 5_000 }).toBe(1);

    // Picture soonest: boxes drawn, nothing held; Boxes exact holds again.
    await setting(page, 'liveHold', 'soonest').check();
    await expect.poll(() => device(page)).toMatchObject({ liveHold: 'soonest' });
    await expect.poll(async () => { const s = (await stats(page))!; return s.boxHold.targetUs === 0 && s.boxes.drawn === 1; }, { timeout: 5_000 }).toBe(true);
    await setting(page, 'liveHold', 'exact').check();
    await expect.poll(async () => (await stats(page))!.boxHold.targetUs, { timeout: 5_000 }).toBeGreaterThan(100_000);

    // The snapshots' choice is kept too.
    await setting(page, 'snapshotBoxes').check();
    await expect.poll(() => device(page)).toMatchObject({ snapshotBoxes: true });

    // Esc closes the menu and gives focus back to the button.
    await page.keyboard.press('Escape');
    await expect(menu(page)).toHaveCount(0);
    await expect(button(page)).toBeFocused();
    await expect(button(page)).toHaveAttribute('aria-expanded', 'false');
    // A press outside closes it and goes no further: the panel stays down.
    await button(page).click();
    await expect(menu(page)).toBeVisible();
    await page.mouse.click(700, 500);
    await expect(menu(page)).toHaveCount(0);
    await page.waitForTimeout(400);
    expect(new URL(page.url()).searchParams.get('panel')).toBeNull();

    // Kept on this device: a new page reads the choices.
    await page.reload();
    await button(page).click();
    await expect(setting(page, 'snapshotBoxes')).toBeChecked();
    await page.keyboard.press('Escape');
    await page.evaluate(() => { for (const key of Object.keys(localStorage)) if (key.startsWith('sw.device.')) localStorage.removeItem(key); });
    await context.close();
  });

  test('the menu has the entries, order and words of the Mac and iOS app’s, on a camera and on the grid', async ({ browser }) => {
    test.setTimeout(60_000);
    const { entries } = (JSON.parse(await readFile(new URL('../../../shared-fixtures/device-settings.json', import.meta.url), 'utf8')) as {
      boxesMenu: { entries: string[] } }).boxesMenu;
    const shown = (page: Page) => menu(page).evaluate((panel) => [...panel.querySelectorAll('.switch-row .title, legend')]
      .map((each) => [...each.childNodes].filter((node) => node.nodeType === Node.TEXT_NODE).map((node) => node.textContent).join('').trim()));
    const now = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    await button(now.page).click();
    expect(await shown(now.page)).toEqual(entries);
    // Camera text is on until it is switched off.
    await expect(setting(now.page, 'showCameraText')).toBeChecked();
    await now.page.goto(`${fixture.origin}/`);
    await now.page.locator('[data-grid-boxes]').click();
    expect(await shown(now.page)).toEqual(entries);
    await now.context.close();
  });

  test('the menu leaves the server’s three rules to Settings → Viewing and keeps what stays per device', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    await button(page).click();
    await expect(menu(page)).toBeVisible();
    // What stays per device: the switch, the classes, the live hold, snapshots.
    for (const name of ['boxes', 'boxesPeople', 'boxesVehicles', 'boxesAnimals', 'boxesOther', 'snapshotBoxes']) await expect(setting(page, name), name).toHaveCount(1);
    await expect(setting(page, 'liveHold')).toHaveCount(2);
    expect(await menu(page).locator('legend').allTextContents()).toEqual(['Classes', 'Picture W', 'Live picture']);
    const note = menu(page).locator('[data-boxes-viewing]');
    await expect(note).toHaveText('Not moving, Labels and Boxes on grid tiles are set for everyone in Settings → Viewing.');
    // Its link opens Settings → Viewing, and the menu closes.
    await note.getByRole('link', { name: 'Settings → Viewing' }).click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/viewing`);
    await expect(menu(page)).toHaveCount(0);
    await expect(page.getByRole('heading', { level: 1, name: 'Viewing' })).toBeVisible();
    await context.close();
  });

  test('a viewer’s menu says an admin sets the server’s three rules for everyone, with no link', async ({ browser }) => {
    test.setTimeout(120_000);
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Viewer', grants: [{ camera_id: cameraId, live: true, playback: true }] });
    const { context, page } = await open(browser, fixture, await fixture.sessionCookie(viewer), `/camera/${cameraId}`);
    await button(page).click();
    await expect(menu(page)).toBeVisible();
    const note = menu(page).locator('[data-boxes-viewing]');
    await expect(note).toHaveText('Not moving, Labels and Boxes on grid tiles are set by an admin for everyone.');
    await expect(note.getByRole('link')).toHaveCount(0);
    // What stays per device is the viewer's to choose, as an admin's.
    for (const name of ['boxes', 'boxesPeople', 'snapshotBoxes']) await expect(setting(page, name), name).toHaveCount(1);
    await expect(setting(page, 'liveHold')).toHaveCount(2);
    await context.close();
  });

  test('the menu fits a 320 px phone, and a tap outside closes it with focus back on the button', async ({ browser }) => {
    test.setTimeout(60_000);
    // On a phone held upright, Boxes moves out of the overlay into the dock's ⋯ menu.
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}?panel=1`, { viewport: { width: 320, height: 640 }, hasTouch: true });
    try {
      const more = page.locator('[data-more]');
      await more.tap();
      await page.locator('[data-more-boxes]').tap();
      await expect(menu(page)).toBeVisible();
      const box = (await menu(page).boundingBox())!;
      // Both edges inside the window, with its margin.
      expect(box.x).toBeGreaterThanOrEqual(12 - 0.5);
      expect(box.x + box.width).toBeLessThanOrEqual(320 - 12 + 0.5);
      // A tap outside the menu closes it and gives focus back to ⋯, as Esc and a click do.
      // Well clear of the menu: a finger's tap a few pixels from it is moved onto it by the browser's touch adjustment
      // (with viewing.v1 the menu is shorter and ends nearer the middle of the window).
      const below = box.y + box.height + 32 < 640 - 8 ? { x: 160, y: Math.round((box.y + box.height + 640) / 2) } : { x: 6, y: 632 };
      await page.touchscreen.tap(below.x, below.y);
      await expect(menu(page)).toHaveCount(0);
      await expect(more).toBeFocused();
    } finally { await context.close(); }
  });

  test('a stalled grid tile drops its boxes when another tab turns them off', async ({ browser }) => {
    test.setTimeout(120_000);
    // A camera on a source of its own, live only, so stopping the source stalls its tile and nothing else.
    const source = await fixture.separateSource();
    const stalling = await fixture.addCamera('Stalling', source.endpoints, 'off');
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    try {
      const grid = await context.newPage();
      await grid.addInitScript(() => { (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true; });
      await grid.goto(fixture.origin + '/');
      type Tiles = Record<string, { stats: LiveStats | null }>;
      const tile = async () => (await grid.evaluate(() =>
        (window as Window & { swGridPictures?: () => { cameras: Tiles } }).swGridPictures?.().cameras ?? {}))[stalling.id]?.stats ?? null;
      await expect.poll(async () => (await tile())?.boxes.drawn ?? 0, { timeout: 60_000, message: 'its tile with a box' }).toBe(1);
      await source.stop();
      // Stalled: no picture has come for two seconds, and the last one keeps its box.
      let last = -1;
      await expect.poll(async () => { const now = (await tile())!.drawn; const same = now === last; last = now; return same; },
        { timeout: 20_000, intervals: [2_000], message: 'the tile stalled' }).toBe(true);
      expect((await tile())!.boxes.drawn).toBe(1);

      // Another tab turns boxes off with B.
      const other = await context.newPage();
      await other.goto(`${fixture.origin}/camera/${cameraId}`);
      await expect(button(other)).toHaveAccessibleName('Boxes');
      await other.locator('main[data-screen]').focus();
      await other.keyboard.press('b');
      await expect(button(other)).toHaveAccessibleName('Boxes off');

      // The stalled tile's picture is drawn again without its box; no new picture came.
      await expect.poll(async () => (await tile())!.boxes.drawn, { timeout: 10_000, message: 'the box gone from the stalled tile' }).toBe(0);
      expect((await tile())!.drawn).toBe(last);
      await other.keyboard.press('b');
      await expect(button(other)).toHaveAccessibleName('Boxes');
      await expect.poll(async () => (await tile())!.boxes.drawn, { timeout: 10_000, message: 'the box back on the stalled tile' }).toBe(1);
      expect((await tile())!.drawn).toBe(last);
    } finally {
      await context.close();
      await source.stop();
      await fixture.removeCamera(fixture.cameras.findIndex(({ id }) => id === stalling.id));
    }
  });

  test('B turns boxes off and on, and the choice survives a reload', async ({ browser }) => {
    test.setTimeout(90_000);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    await expect.poll(async () => (await stats(page))?.boxes.drawn ?? 0, { timeout: 30_000 }).toBe(1);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('b');
    await expect(button(page)).toHaveAccessibleName('Boxes off');
    await expect.poll(async () => (await stats(page))!.boxes.drawn, { timeout: 5_000 }).toBe(0);
    await page.reload();
    await expect(button(page)).toHaveAccessibleName('Boxes off');
    await expect.poll(async () => (await stats(page))?.drawn ?? 0, { timeout: 30_000 }).toBeGreaterThan(5);
    expect((await stats(page))!.boxes.drawn).toBe(0);
    expect((await stats(page))!.boxHold.targetUs).toBe(0);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('B');
    await expect(button(page)).toHaveAccessibleName('Boxes');
    await expect.poll(async () => (await stats(page))!.boxes.drawn, { timeout: 5_000 }).toBe(1);
    await expect.poll(() => device(page)).toMatchObject({ boxes: true });
    await context.close();
  });

  test('chip: Boxes behind, once the hold the boxes need passes 0.4 s; live is held no further', async ({ browser }) => {
    test.setTimeout(90_000);
    // A slow server: each detection takes 0.6 s, so every sample comes at least that late and the hold boxes need is
    // past 0.4 s.
    await fixture.delayAnalysis(600);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    try {
      await expect(chip(page)).toHaveAttribute('data-boxes-chip', 'behind', { timeout: 30_000 });
      await expect(chip(page)).toHaveText(/^Boxes behind · \d+\.\d s$/);
      const hold = (await stats(page))!.boxHold;
      expect(hold.neededUs).toBeGreaterThan(400_000);
      // Held no further than 0.4 s, or less where the view's decoded memory carries less (a 4K stream).
      expect(hold.targetUs).toBeLessThanOrEqual(400_000);
      expect(hold.targetUs).toBeLessThan(hold.neededUs);
      expect(hold.us).toBeLessThanOrEqual(400_000);
      // Boxes off: nothing is missing, so nothing to say.
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press('b');
      await expect(chip(page)).toHaveCount(0);
      await page.keyboard.press('b');
      await expect(chip(page)).toHaveAttribute('data-boxes-chip', 'behind', { timeout: 10_000 });
    } finally {
      await fixture.delayAnalysis(null);
      await context.close();
    }
  });

  test('chip: Boxes unavailable, on a stream the server cannot line boxes up with', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    const profile = (await stats(page))!.profile;
    // Analysed on the other stream, whose view is not this one's: this stream's health warns overlays_unaligned.
    await analysis({ source: profile === 'main' ? 'sub' : 'main', overlay_view: 'separate' });
    try {
      await expect(chip(page)).toHaveAttribute('data-boxes-chip', 'unavailable', { timeout: 30_000 });
      await expect(chip(page)).toHaveText('Boxes unavailable');
      await expect(chip(page)).toHaveAttribute('title', 'The server cannot line up boxes with this stream');
    } finally {
      await analysis({});
    }
    await expect(chip(page)).toHaveCount(0, { timeout: 30_000 });
    await context.close();
  });

  test('chip: Detection paused, from the camera\'s analysis health', async ({ browser }) => {
    test.setTimeout(150_000);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`);
    await analysis({ enabled: false });
    try {
      await expect(chip(page)).toHaveAttribute('data-boxes-chip', 'paused', { timeout: 30_000 });
      await expect(chip(page)).toHaveText('Detection paused');
      // The server sends a Timing of zero for a paused camera: nothing is held.
      await expect.poll(async () => (await stats(page))!.boxHold.us, { timeout: 15_000 }).toBe(0);
      await expect(button(page)).toHaveAccessibleName('Boxes');
    } finally {
      await analysis({});
    }
    await expect(chip(page)).toHaveCount(0, { timeout: 30_000 });
    await expect.poll(analysisState, { timeout: 60_000, intervals: [1_000] }).toBe('running');
    await context.close();
  });

  test('a camera opened before /info offered analysis keeps no boxes when recorded footage opens after it does', async ({ browser }) => {
    test.setTimeout(150_000);
    // Half a minute of footage behind the playhead for one jump back.
    await expect.poll(async () => (await fixture.api<Info>('GET', '/info')).value.now_us, { timeout: 90_000, intervals: [2_000] }).toBeGreaterThan(startedUs + 45 * SEC);
    let offered = false;
    const lanes: { kind: string; tracks: boolean }[] = [];
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}?panel=1`, undefined, async (page) => {
      // The server's /info without analysis.v1 until `offered`.
      await page.route('**/v0/info', async (route) => {
        const response = await route.fetch();
        const info = await response.json() as Info;
        await route.fulfill({ response, json: offered ? info : { ...info, capabilities: info.capabilities.filter((name) => name !== 'analysis.v1') } });
      });
      page.on('websocket', (socket) => {
        if (!socket.url().includes('/v0/media')) return;
        const record = (value: unknown) => {
          for (const lane of (value as { lanes?: { tracks: boolean; source: { kind: string } }[] }).lanes ?? []) lanes.push({ kind: lane.source.kind, tracks: lane.tracks });
        };
        const initial = new URL(socket.url()).searchParams.get('initial');
        if (initial) record(JSON.parse(initial));
        socket.on('framesent', ({ payload }) => {
          if (typeof payload === 'string' && (JSON.parse(payload) as { type?: string }).type === 'subscribe') record(JSON.parse(payload));
        });
      });
    });
    try {
      await noBoxesInMenu(page);
      expect(lanes.some(({ tracks }) => tracks)).toBe(false);
      // The server now offers analysis, and the page reads /info again (as on becoming visible).
      offered = true;
      const read = page.waitForResponse((response) => new URL(response.url()).pathname === '/v0/info');
      await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
      await read;
      // Recorded footage on this screen: its lane asks for no boxes, and B still does nothing.
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press('r');
      await expect.poll(() => lanes.filter(({ kind }) => kind === 'recorded').length, { timeout: 20_000, message: 'a recorded lane' }).toBeGreaterThan(0);
      expect(lanes.filter(({ kind }) => kind === 'recorded').every(({ tracks }) => !tracks)).toBe(true);
      await noBoxesInMenu(page);
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press('b');
      expect(await device(page)).not.toHaveProperty('boxes');
    } finally {
      await page.unrouteAll({ behavior: 'ignoreErrors' });
      await context.close();
    }
  });

  test('a camera without detection has nothing about boxes in its menu, on a desktop and on a phone; the grid’s menu still has them', async ({ browser }) => {
    test.setTimeout(150_000);
    const off = async (page: Page) => {
      await withoutDetection(page);
      await page.addInitScript(() => localStorage.setItem('sw.device.boxes', 'false'));
    };
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}`, undefined, off);
    // Boxes are off on this device, which says nothing about a camera that has none.
    await expect(button(page)).toHaveAccessibleName('Boxes');
    await expect(button(page)).toHaveAttribute('title', 'How the picture fits (W)');
    await noBoxesInMenu(page);
    await page.goto(`${fixture.origin}/`);
    await page.locator('[data-grid-boxes]').click();
    await expect(setting(page, 'boxes')).toBeVisible();
    await expect(setting(page, 'liveHold', 'exact')).toBeVisible();
    await context.close();

    const phone = await open(browser, fixture, cookie, `/camera/${cameraId}?panel=1`, { viewport: { width: 390, height: 844 }, hasTouch: true }, off);
    await phone.page.locator('[data-more]').click();
    // Nor does it say whether they are on.
    await expect(phone.page.locator('[data-more-boxes]')).toHaveText('Boxes');
    await phone.page.locator('[data-more-boxes]').click();
    await expect(menu(phone.page)).toBeVisible();
    await expect(menu(phone.page).locator('.switch-row .title')).toHaveText(['Show camera text']);
    await expect(menu(phone.page).locator('legend')).toHaveCount(0);
    await phone.context.close();
  });

  test('Settings → This device: every switch is described by its help, and the link under Boxes is a line high in a narrow window', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize({ width: 640, height: 900 });
    await page.goto(`${fixture.origin}/settings/device`);
    const link = page.locator('[data-viewing-link]');
    await expect(link).toBeVisible();
    expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(false);
    await expect(link).toHaveCSS('display', 'inline');
    const switches = page.locator('[data-settings-row] [role="switch"]');
    await expect(switches).toHaveCount(6);
    for (const each of await switches.all()) await expect(each).toHaveAccessibleDescription(/\w+ .*\.$/);
  });

  test('chip: No boxes at 8×, while recorded footage plays at a key-picture speed', async ({ browser }) => {
    test.setTimeout(150_000);
    // A minute of footage behind the playhead after two jumps back.
    const ready = startedUs + 75 * SEC;
    await expect.poll(async () => (await fixture.api<Info>('GET', '/info')).value.now_us, { timeout: 90_000, intervals: [2_000] }).toBeGreaterThan(ready);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${cameraId}?panel=1`);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('r');
    await page.keyboard.press('r');
    await expect(page.locator('[data-speed]')).toBeEnabled({ timeout: 10_000 });
    for (const speed of ['8', '16', '32']) {
      await page.keyboard.press('l');
      await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', speed);
    }
    await expect(chip(page)).toHaveAttribute('data-boxes-chip', 'fast', { timeout: 10_000 });
    await expect(chip(page)).toHaveText('No boxes at 8×');
    // Back to 4×: boxes again, no chip.
    await page.keyboard.press('j');
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '16');
    await expect(chip(page)).toHaveCount(0);
    await context.close();
  });
});

test.describe('the box controls without analysis', () => {
  let fixture: RecorderFixture;
  let cookie: Cookie;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(1, 'h264');
    cookie = await fixture.sessionCookie();
  });
  test.afterAll(async () => { await fixture?.close(); });

  test('nothing about boxes in the menu, B does nothing, no chip, and live is never held', async ({ browser }) => {
    test.setTimeout(90_000);
    const { context, page } = await open(browser, fixture, cookie, `/camera/${fixture.cameras[0].id}`);
    await expect(page.locator('[data-stream-chip]')).toBeVisible();
    await noBoxesInMenu(page);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('b');
    expect(await device(page)).not.toHaveProperty('boxes');
    for (let i = 0; i < 6; i++) {
      const s = (await stats(page))!;
      expect(s.boxHold).toMatchObject({ us: 0, targetUs: 0, neededUs: 0, behindUs: null });
      await page.waitForTimeout(500);
    }
    await expect(chip(page)).toHaveCount(0);
    await context.close();
  });

  test('without camera text either, the button is there for Fill and Whole; a phone held upright, always whole, has no Boxes in its ⋯', async ({ browser }) => {
    test.setTimeout(90_000);
    const noText = async (page: Page) => { await page.route('**/v0/info', async (route) => {
      const response = await route.fetch();
      const info = await response.json() as Info;
      await route.fulfill({ response, json: { ...info, capabilities: info.capabilities.filter((name) => name !== 'viewing.text_overlays') } });
    }); };
    const address = `/camera/${fixture.cameras[0].id}`;
    const { context, page } = await open(browser, fixture, cookie, address, undefined, noText);
    await button(page).click();
    await expect(menu(page).locator('legend')).toHaveText(['Picture W']);
    await expect(menu(page).locator('.switch-row')).toHaveCount(0);
    await menu(page).getByRole('radio', { name: 'Whole' }).check();
    await expect.poll(() => device(page)).toMatchObject({ cameraFit: 'whole' });
    await context.close();

    const phone = await open(browser, fixture, cookie, `${address}?panel=1`, { viewport: { width: 390, height: 844 }, hasTouch: true }, noText);
    await phone.page.locator('[data-more]').click();
    await expect(phone.page.getByRole('menuitem', { name: 'Camera settings', exact: true })).toBeVisible();
    await expect(phone.page.locator('[data-more-boxes]')).toHaveCount(0);
    await phone.context.close();
  });
});
