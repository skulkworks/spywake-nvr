import { expect, test, type BrowserContext, type Cookie, type Page, type Request } from '@playwright/test';
import type { CameraState, IncidentItem, IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { frameRefused } from './sample-stills';

// Camera states in the web client in Chrome and WebKit,
// against the fixture server built with its test hooks. Every context goes through useLoopbackApp before its first
// page, and every browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing
// here saves, opens or attaches a picture of a camera: assertions read the address, attributes, text, the requests the
// page sends and the screens' own readouts (`swOverview`, with the diagnostics switch on).
//
// The server's hooks used: holding a location away is its directory renamed and back (as the server's removal tests
// do); a lost answer
// is `fixture-lose-response`, which holds the answer of one state change or removal after it commits.

const S = 1_000_000;
const REMOVING = 'Removed. Deleting its footage and events…';
const LOCATION = 'Synthetic footage';

type TestWindow = Window & {
  swDiagnostics?: boolean;
  swOverview?: () => { rows: { id: string }[]; failed: string[]; inFlight: number };
  __cspViolations?: string[];
  __downloadLinks?: string[];
};

const screen = (page: Page) => page.locator('[data-camera-screen]');
const tiles = (page: Page) => page.locator('a.tile');
const tileIds = (page: Page) => tiles(page).evaluateAll((items) => items.map((item) => item.getAttribute('data-camera')!));
const overviewRows = (page: Page) => page.evaluate(() => (window as TestWindow).swOverview?.().rows.map((row) => row.id) ?? null);
const settingsRow = (page: Page, id: string) => page.locator(`[data-settings-camera="${id}"]`);
const stateControl = (page: Page, id: string) => page.locator(`[data-state-control="${id}"]`);
const downloadLinks = (page: Page) => page.evaluate(() => (window as TestWindow).__downloadLinks ?? []);

/**
 * Turns the diagnostics switch on before the page loads, holds the page's download links (recorded, never followed),
 * and collects content-policy violations, `<style>` elements, page errors and console errors. WebKit's report of a media
 * socket closed while it connects, on leaving a camera, is not one; nor is the browser's own line for an answer the
 * test causes on purpose (`allowed`).
 */
async function watch(page: Page, browserName: string, origin: string, allowed: readonly RegExp[] = []) {
  await page.addInitScript(() => {
    const w = window as TestWindow;
    w.swDiagnostics = true;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    const links: string[] = [];
    w.__downloadLinks = links;
    const click = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function (this: HTMLAnchorElement) {
      if (this.hasAttribute('download')) { links.push(this.href); return; }
      return click.call(this);
    };
  });
  const errors: string[] = [];
  const media = `${origin.replace(/^https:/, 'wss:')}/v0/media?`;
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() !== 'error' || allowed.some((pattern) => pattern.test(text))) return;
    // A thumbnail's frame look refused (a camera removed or stopped while it waited): the thumbnail shows words for it.
    if (frameRefused(text, message.location().url)) return;
    if (browserName === 'webkit' && text.includes(media) && text.endsWith('WebSocket is closed before the connection is established.')) return;
    errors.push(`console: ${text} (${message.location().url})`);
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0 });
    expect(errors, where).toEqual([]);
  };
}

/**
 * Lets the mirror's messages to the page be held and let go in order: while held, the page sees no change the server
 * makes, so only its own reads can tell it.
 */
async function holdableMirror(page: Page) {
  let held = false;
  const queue: (() => void)[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (held) queue.push(() => ws.send(message));
      else ws.send(message);
    });
  });
  return {
    hold() { held = true; },
    release() {
      held = false;
      for (const send of queue.splice(0)) send();
    },
  };
}

/** Answers the page's next `GET /v0/cameras/{id}` with a 503, once; it counts the reads that reached the server after. */
async function unavailableOnce(page: Page, id: string) {
  const reads = { refused: 0, passed: 0 };
  await page.route(`**/v0/cameras/${id}`, async (route) => {
    if (route.request().method() !== 'GET') return route.fallback();
    if (reads.refused === 0) {
      reads.refused++;
      return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Not now' }) });
    }
    reads.passed++;
    return route.fallback();
  });
  return reads;
}

async function closedIncidents(fixture: RecorderFixture, cameraId: string): Promise<IncidentItem[]> {
  const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${cameraId}&kinds=object&order=desc&limit=100`);
  return res.value.items.filter((item) => item.end_us != null);
}

test.describe('camera states', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** Camera 1 (its state is changed), Camera 2, Camera 3 (removed with counts), and two more recording copies. */
  let A: string, B: string, C: string;
  let saveRemoved: string;
  let awayRemoved: string;
  let eventOfA: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(600_000);
    fixture = await RecorderFixture.start(3, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    [A, B, C] = fixture.cameras.map((camera) => camera.id);
    // Two more cameras on Camera 2's and Camera 3's sources, recording: one is removed between Save clip's HEAD and
    // GET, the other while its location is away.
    saveRemoved = (await fixture.addCamera('Camera 4', fixture.cameras[1].config.endpoints as { main: string; sub: string })).id;
    awayRemoved = (await fixture.addCamera('Camera 5', fixture.cameras[2].config.endpoints as { main: string; sub: string })).id;
    // One walk on every camera: an event of Camera 1 to link to, and events of Camera 3 to count.
    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 5 * S;
    await fixture.scriptAnalysis([{ from_us: base, to_us: base + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] }]);
    await expect.poll(async () => (await closedIncidents(fixture, A)).length, { timeout: 300_000, message: 'a closed incident on Camera 1' }).toBeGreaterThanOrEqual(1);
    await expect.poll(async () => (await closedIncidents(fixture, C)).length, { timeout: 120_000, message: 'a closed incident on Camera 3' }).toBeGreaterThanOrEqual(1);
    await fixture.scriptAnalysis([]);
    [eventOfA] = await closedIncidents(fixture, A);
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

  const serverState = async (id: string) => ((await fixture.api<Item_for_Camera>('GET', '/cameras/' + id)).value.value as { state?: CameraState }).state;
  async function setAll(ids: readonly string[], state: CameraState) {
    for (const id of ids) {
      if ((await serverState(id)) !== state) await fixture.setCameraState(id, state);
    }
  }

  test('each state set through Settings: the grid, the camera list, the number keys, the timeline, the camera view, a direct link, an event link and the events browser', async ({ context, page, browserName }) => {
    test.setTimeout(300_000);
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);

    // Settings opens on Cameras for an admin, with This device in its sidebar; /settings/cameras is the same page.
    await page.goto(`${fixture.origin}/settings`);
    await expect(page.locator('[data-settings-section]')).toHaveCount(1);
    await expect(page.locator('[data-settings-section="cameras"]')).toBeVisible();
    await expect(page.locator('nav[data-settings-nav] a[data-settings-link="device"]')).toBeVisible();
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.getByRole('heading', { level: 1, name: 'Cameras' })).toBeVisible();
    await expect(page.locator('[data-settings-section="cameras"]')).toContainText('Changes here apply on every device signed in to this server.');
    expect(await page.locator('[data-settings-camera]').evaluateAll((rows) => rows.map((row) => row.getAttribute('data-settings-camera')))).toEqual([A, B, C, saveRemoved, awayRemoved]);
    await expect(settingsRow(page, A).locator('[data-state-words]')).toHaveText('Live', { timeout: 20_000 });
    await expect(page.locator('[data-state-help] dt')).toHaveText(['Active', 'Hidden', 'Disabled']);
    await expect(stateControl(page, A)).toHaveAttribute('data-state', 'active');

    await page.goto(`${fixture.origin}/`);
    await expect(tiles(page)).toHaveCount(5);
    const gridBefore = await tileIds(page);

    // Hidden: applies at once, with no confirm.
    await page.goto(`${fixture.origin}/settings/cameras`);
    await stateControl(page, A).locator('[data-state-option="hidden"]').click();
    await expect(stateControl(page, A)).toHaveAttribute('data-state', 'hidden');
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    await expect.poll(() => serverState(A)).toBe('hidden');

    // The grid has no tile for it.
    await page.goto(`${fixture.origin}/`);
    await expect(tiles(page)).toHaveCount(4);
    const grid = await tileIds(page);
    expect(grid).not.toContain(A);
    // The camera list: the grid's cameras, then "Hidden from the grid" and Camera 1.
    await page.goto(`${fixture.origin}/camera/${B}`);
    await page.locator('[data-switcher-button]').click();
    await expect(page.locator('[data-switcher-group="hidden"]')).toHaveText('Hidden from the grid');
    const listed = await page.locator('[data-switcher-row]').evaluateAll((rows) => rows.map((row) => row.getAttribute('data-switcher-row')));
    expect(listed.slice(-1)).toEqual([A]);
    expect(new Set(listed.slice(0, -1))).toEqual(new Set(grid));
    await page.keyboard.press('Escape');
    // The real number keys on the camera screen open the grid's cameras, never the hidden one.
    await page.goto(`${fixture.origin}/`);
    await expect(tiles(page)).toHaveCount(4);
    // The grid's order settles once every tile has its picture (Fit all goes by their proportions).
    await expect(page.locator('a.tile canvas.shown')).toHaveCount(4, { timeout: 30_000 });
    const byKey = await tiles(page).evaluateAll((items) => Object.fromEntries(items.map((item) => [item.getAttribute('aria-keyshortcuts'), item.getAttribute('data-camera')])));
    // Opened from its tile, as a person does, so the camera screen has the order the grid drew (a fresh load of the
    // camera's address has only the catalog's).
    await page.locator(`a.tile[data-camera="${B}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-camera', B);
    for (const key of ['1', '2', '3', '4']) {
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press(key);
      await expect(page).toHaveURL(`${fixture.origin}/camera/${byKey[key]}`);
    }
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('5');
    await page.waitForTimeout(500);
    expect(new URL(page.url()).pathname).toBe(`/camera/${byKey['4']}`);
    // The all-cameras timeline: the grid's rows, the divider, then Camera 1.
    await page.goto(`${fixture.origin}/?ov=1`);
    await expect(page.locator('[data-overview-divider="Hidden from the grid"]')).toBeVisible();
    await expect.poll(() => overviewRows(page)).toEqual([...grid, 'divider:Hidden from the grid', A]);
    // A direct link and an event link open it as an Active camera.
    await page.goto(`${fixture.origin}/camera/${A}`);
    await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
    await page.goto(`${fixture.origin}/camera/${A}?ev=${eventOfA.id}`);
    await expect(screen(page)).toHaveAttribute('data-selected-event', eventOfA.id, { timeout: 20_000 });
    // The events browser: its rows with no chip.
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator(`[data-event-row="${eventOfA.id}"]`)).toBeVisible({ timeout: 20_000 });
    await expect(page.locator(`[data-event-row="${eventOfA.id}"] [data-row-disabled]`)).toHaveCount(0);
    await policy('Camera 1 hidden');

    // Disabled: asks first, Cancel focused.
    await page.goto(`${fixture.origin}/settings/cameras`);
    await stateControl(page, A).locator('[data-state-option="disabled"]').click();
    const confirm = page.getByRole('dialog', { name: 'Disable Camera 1?' });
    await expect(confirm).toContainText('It stops recording and detecting events until you make it active again. Its past events stay in Events, without playback.');
    await expect(confirm.locator('[data-dialog-cancel]')).toBeFocused();
    await confirm.locator('[data-dialog-disable]').click();
    await expect(confirm).toHaveCount(0);
    await expect(stateControl(page, A)).toHaveAttribute('data-state', 'disabled');
    await expect(settingsRow(page, A).locator('[data-state-words]')).toHaveText('Off');
    await expect.poll(() => serverState(A)).toBe('disabled');

    await page.goto(`${fixture.origin}/`);
    await expect(tiles(page)).toHaveCount(4);
    expect(await tileIds(page)).not.toContain(A);
    // Not in the camera list at all.
    await page.goto(`${fixture.origin}/camera/${B}`);
    await page.locator('[data-switcher-button]').click();
    await expect(page.locator('[data-switcher-row]')).toHaveCount(4);
    await expect(page.locator(`[data-switcher-row="${A}"]`)).toHaveCount(0);
    await expect(page.locator('[data-switcher-group="hidden"]')).toHaveCount(0);
    await page.keyboard.press('Escape');
    // The timeline: under "Disabled", faded, opening nothing.
    await page.goto(`${fixture.origin}/?ov=1`);
    await expect.poll(() => overviewRows(page)).toEqual([...grid, 'divider:Disabled', A]);
    await expect(page.locator(`[data-overview-row="${A}"][data-overview-disabled]`)).toHaveAttribute('title', 'Camera 1 is disabled');
    await expect(page.locator(`a[data-overview-row="${A}"]`)).toHaveCount(0);
    // A direct link: the disabled page.
    await page.goto(`${fixture.origin}/camera/${A}`);
    await expect(screen(page)).toHaveAttribute('data-state', 'disabled', { timeout: 15_000 });
    await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 is disabled');
    await expect(screen(page)).toContainText('It isn’t recording. Its past events are in Events, without playback.');
    const seeEvents = new URL((await page.locator('[data-see-events]').getAttribute('href'))!, fixture.origin);
    expect([seeEvents.pathname, Object.fromEntries(seeEvents.searchParams)]).toEqual(['/events', { cams: A, days: 'all' }]);
    await expect(page.locator('[data-make-active]')).toHaveAttribute('href', '/settings/cameras');
    await expect(screen(page).locator('canvas')).toHaveCount(0);
    // An event link: the event's snapshot part with its headline and time, over the same page.
    await page.goto(`${fixture.origin}/camera/${A}?ev=${eventOfA.id}`);
    await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', /^(picture|no-picture)$/, { timeout: 15_000 });
    await expect(page.locator('[data-event-headline]')).toBeVisible();
    await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 is disabled');
    // The events browser: the chip, the disabled player note, and the checklist's own group.
    await page.goto(`${fixture.origin}/events`);
    const row = page.locator(`[data-event-row="${eventOfA.id}"]`);
    await expect(row.locator('[data-row-disabled]')).toHaveText('Disabled', { timeout: 20_000 });
    await row.click();
    const player = page.locator('[data-events-player]');
    await expect(player.locator('[data-player-disabled]')).toContainText('Camera 1 is disabled, so this event’s footage can’t be played.');
    await expect(player.locator('[data-player-make-active]')).toHaveAttribute('href', '/settings/cameras');
    await page.locator('[data-open-filters]').click();
    await expect(page.locator(`[data-disabled-cameras] [data-camera-option="${A}"]`)).toHaveCount(1);
    await page.keyboard.press('Escape');
    await policy('Camera 1 disabled');

    // Back to Active from Disabled: at once, and its tile is back in its place.
    await page.goto(`${fixture.origin}/settings/cameras`);
    await stateControl(page, A).locator('[data-state-option="active"]').click();
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    await expect(stateControl(page, A)).toHaveAttribute('data-state', 'active');
    await expect.poll(() => serverState(A)).toBe('active');
    await page.goto(`${fixture.origin}/`);
    await expect(tiles(page)).toHaveCount(5);
    expect(await tileIds(page)).toEqual(gridBefore);
    await policy('Camera 1 active again');
  });

  test('disabled while live, while paused at a time and while an event is selected: active again, each comes back where it was', async ({ context, page, browserName }) => {
    test.setTimeout(240_000);
    await open(context, page);
    // The disabled page's snapshot answered 503 once on purpose.
    const policy = await watch(page, browserName, fixture.origin, [/status of 503/]);
    const at = () => page.evaluate(() => Number(document.querySelector('[data-camera-screen]')?.getAttribute('data-picture-us') || NaN));
    try {
      // Live: the disabled page, nothing written into the address; active again, live.
      await page.goto(`${fixture.origin}/camera/${A}`);
      await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
      await fixture.setCameraState(A, 'disabled');
      await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 was disabled', { timeout: 15_000 });
      expect(new URL(page.url()).search).toBe('');
      await fixture.setCameraState(A, 'active');
      await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
      expect(new URL(page.url()).search).toBe('');

      // Paused at a time: the time on screen goes into the address; a reload shows the disabled page and keeps it;
      // active again, the camera view opens there, paused.
      // A time recorded before any state change (disabling leaves a gap in the footage): during the event's walk.
      const t = eventOfA.activity_start_us + S;
      await page.goto(`${fixture.origin}/camera/${A}?t=${t}`);
      await expect.poll(at, { timeout: 30_000 }).toBeGreaterThan(t - 2 * S);
      await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|playing)$/, { timeout: 15_000 });
      if ((await screen(page).getAttribute('data-playback')) !== 'paused') {
        await page.locator('main[data-screen]').focus();
        await page.keyboard.press(' ');
      }
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
      const held = await at();
      await fixture.setCameraState(A, 'disabled');
      await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 was disabled', { timeout: 15_000 });
      await expect.poll(() => Number(new URL(page.url()).searchParams.get('t'))).toBe(Math.round(held));
      await page.reload();
      await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 is disabled', { timeout: 15_000 });
      expect(Number(new URL(page.url()).searchParams.get('t'))).toBe(Math.round(held));
      await fixture.setCameraState(A, 'active');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 30_000 });
      await expect.poll(async () => Math.abs((await at()) - held), { timeout: 20_000 }).toBeLessThan(S);

      // An event selected, paused a few seconds into it: it stays in the address and selected (its snapshot on the
      // disabled page); active again, the event is selected at the exact picture it showed, still paused.
      await page.goto(`${fixture.origin}/camera/${A}?ev=${eventOfA.id}`);
      await expect(screen(page)).toHaveAttribute('data-selected-event', eventOfA.id, { timeout: 20_000 });
      await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 30_000 });
      await expect.poll(at, { timeout: 30_000 }).toBeGreaterThan(eventOfA.start_us + 2 * S);
      await page.locator('main[data-screen]').focus();
      await page.keyboard.press(' ');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
      // A picture on its way as it pauses still lands: the time once it stands.
      let inEvent = await at();
      await expect.poll(async () => { const was = inEvent; inEvent = await at(); return inEvent === was; }, { intervals: [500] }).toBe(true);
      expect(inEvent).toBeGreaterThan(eventOfA.start_us + 2 * S);
      // The disabled page's first ask for the event's picture answers 503, as while its store is away: "Picture not
      // available right now", with Try again, and it is asked for again by itself.
      let snapshotRefused = 0;
      let armed = false;
      await page.route('**/v0/snapshots/*', async (route) => {
        const url = new URL(route.request().url());
        if (!armed || url.searchParams.has('crop') || snapshotRefused > 0) return route.fallback();
        snapshotRefused++;
        return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Not now' }) });
      });
      armed = true;
      await fixture.setCameraState(A, 'disabled');
      await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 was disabled', { timeout: 15_000 });
      expect(new URL(page.url()).searchParams.get('ev')).toBe(eventOfA.id);
      if (eventOfA.snapshot) {
        await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', 'unavailable', { timeout: 15_000 });
        await expect(page.locator('[data-event-picture-unavailable]')).toContainText('Picture not available right now');
        await expect(page.locator('[data-snapshot-retry]')).toHaveText('Try again');
        expect(snapshotRefused).toBe(1);
      }
      await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', /^(picture|no-picture)$/, { timeout: 15_000 });
      await fixture.setCameraState(A, 'active');
      await expect(screen(page)).toHaveAttribute('data-selected-event', eventOfA.id, { timeout: 30_000 });
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 30_000 });
      await expect.poll(at, { timeout: 20_000 }).toBe(inEvent);
      // And it stays there, paused.
      await page.waitForTimeout(1_500);
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
      expect(await at()).toBe(inEvent);
      await policy('after coming back');
    } finally {
      await fixture.setCameraState(A, 'active');
    }
  });

  test('disabled, and separately removed, between Save clip’s HEAD and GET: the GET is refused, and the page said only that it was saving', async ({ context, page, browserName }) => {
    test.setTimeout(180_000);
    await open(context, page);
    // The test asks for the GET itself, and its refusals are the point.
    const policy = await watch(page, browserName, fixture.origin, [/status of (409|404)/]);
    const saveFrom = async (id: string) => {
      await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
      await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
      const before = (await downloadLinks(page)).length;
      await page.locator('[data-save]').click();
      await page.locator(`[data-dock-menu="save"] [data-save-length="${30 * S}"]`).click();
      await expect(page.locator('[data-dock-toast]')).toHaveAttribute('data-dock-toast', /^saving/, { timeout: 15_000 });
      await expect.poll(async () => (await downloadLinks(page)).length).toBe(before + 1);
      return (await downloadLinks(page))[before];
    };
    const get = (href: string) => page.evaluate(async (url) => {
      const res = await fetch(url, { cache: 'no-store' });
      const body = await res.text();
      return { status: res.status, code: res.headers.get('X-Error-Code') ?? (body ? (JSON.parse(body) as { code?: string }).code ?? null : null) };
    }, href);
    try {
      const link = await saveFrom(A);
      await fixture.setCameraState(A, 'disabled');
      await expect(page.locator('[data-disabled-headline]')).toHaveText('Camera 1 was disabled', { timeout: 15_000 });
      expect(await get(link)).toEqual({ status: 409, code: 'camera_disabled' });
      await expect(page.locator('body')).not.toContainText('can’t be saved');
    } finally {
      await fixture.setCameraState(A, 'active');
    }
    // The refused GET gave back the slot its HEAD reserved: the next save starts at once.
    const link = await saveFrom(saveRemoved);
    await fixture.removeCamera(fixture.cameras.findIndex((camera) => camera.id === saveRemoved));
    await expect(page.locator('[data-removed-headline]')).toHaveText('Camera 4 was removed', { timeout: 15_000 });
    await expect(screen(page)).toContainText('Its footage and events are being deleted.');
    expect((await get(link)).status).toBe(404);
    await expect(page.locator('body')).not.toContainText('can’t be saved');
    await policy('after the refused downloads');
  });

  test('a fresh visit to a grid whose cameras are all Hidden, then all Disabled: the empty state, and the timeline from its button and from T', async ({ context, page, browserName }) => {
    test.setTimeout(180_000);
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);
    const ids = [A, B, C, awayRemoved];
    try {
      await setAll(ids, 'hidden');
      await page.goto(`${fixture.origin}/`);
      const empty = page.locator('[data-grid-empty="none-active"]');
      await expect(empty).toContainText('No cameras in the grid.');
      await expect(empty).toContainText('Hidden cameras still record and open from here:');
      await expect(empty.locator('[data-grid-hidden-camera]')).toHaveCount(ids.length);
      await expect(empty.locator('a[href="/settings/cameras"]')).toHaveText('Settings → Cameras');
      await expect(tiles(page)).toHaveCount(0);
      // With no camera on the grid nothing offers the timeline; T still opens it, for what these cameras recorded.
      await expect(page.locator('[data-overview-toggle]')).toHaveCount(0);
      await expect(page.locator('[data-overview]')).toHaveCount(0);
      await page.keyboard.press('t');
      await expect(page.locator('[data-overview]')).toBeVisible();
      await expect.poll(() => overviewRows(page)).toEqual(['divider:Hidden from the grid', ...ids]);
      await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
      // A hidden camera's button opens it.
      await empty.locator(`[data-grid-hidden-camera="${B}"]`).click();
      await expect(page).toHaveURL(`${fixture.origin}/camera/${B}`);
      await policy('all hidden');

      await setAll(ids, 'disabled');
      await page.goto(`${fixture.origin}/`);
      await expect(empty).toContainText('All cameras are disabled.');
      await expect(empty.locator('[data-grid-hidden-camera]')).toHaveCount(0);
      await expect(page.locator('[data-overview-toggle]')).toHaveCount(0);
      await page.keyboard.press('t');
      await expect(page.locator('[data-overview]')).toBeVisible();
      await expect.poll(() => overviewRows(page)).toEqual(['divider:Disabled', ...ids]);
      await policy('all disabled');
    } finally {
      await setAll(ids, 'active');
    }
  });

  test('the last grid camera made Hidden while the timeline is open: the sheet stays, its row under the divider', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);
    const others = [B, C, awayRemoved];
    try {
      await setAll(others, 'hidden');
      await page.goto(`${fixture.origin}/?ov=1`);
      await expect(tiles(page)).toHaveCount(1);
      await expect.poll(() => overviewRows(page)).toEqual([A, 'divider:Hidden from the grid', ...others]);
      await fixture.setCameraState(A, 'hidden');
      await expect(page.locator('[data-grid-empty="none-active"]')).toBeVisible({ timeout: 15_000 });
      await expect(tiles(page)).toHaveCount(0);
      await expect(page.locator('[data-overview]')).toBeVisible();
      await expect.poll(() => overviewRows(page)).toEqual(['divider:Hidden from the grid', A, ...others]);
      await expect(page).toHaveURL(`${fixture.origin}/?ov=1`);
      await policy('the last camera hidden');
    } finally {
      await setAll([A, ...others], 'active');
    }
  });

  test('removed with its counts on screen: it leaves every screen, and the timeline asks again without it', async ({ context, page, browserName }) => {
    test.setTimeout(180_000);
    await open(context, page);
    // The timeline's batch held until after the removal answers 404, which is the point; and the cold link to one of
    // its events asks for the event, which answers 404.
    const policy = await watch(page, browserName, fixture.origin, [/status of 404/]);
    const timeline = await context.newPage();
    const timelinePolicy = await watch(timeline, browserName, fixture.origin, [/status of 404/]);
    const events = await context.newPage();
    const eventsPolicy = await watch(events, browserName, fixture.origin);
    const eventsOfC = await closedIncidents(fixture, C);

    // The timeline's first coverage batch is held until the camera is removed, so it reaches the server after.
    let release!: () => void;
    const released = new Promise<void>((done) => { release = done; });
    const batches: { cameras: string[]; status: number | 'cancelled' | null; request: Request }[] = [];
    await timeline.route('**/v0/coverage?*', async (route) => {
      const cameras = (new URL(route.request().url()).searchParams.get('cameras') ?? '').split(',');
      if (cameras.includes(C)) await released;
      await route.continue();
    });
    timeline.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname === '/v0/coverage') batches.push({ cameras: (url.searchParams.get('cameras') ?? '').split(','), status: null, request });
    });
    timeline.on('requestfinished', async (request) => {
      const batch = batches.find((entry) => entry.request === request);
      if (batch) batch.status = (await request.response())?.status() ?? null;
    });
    timeline.on('requestfailed', (request) => {
      const batch = batches.find((entry) => entry.request === request);
      if (batch) batch.status = 'cancelled';
    });
    await timeline.goto(`${fixture.origin}/?ov=1`);
    await expect.poll(() => overviewRows(timeline)).toContain(C);
    await expect.poll(() => batches.some((batch) => batch.cameras.includes(C))).toBe(true);
    await events.goto(`${fixture.origin}/events`);
    await expect(events.locator(`[data-event-row="${eventsOfC[0].id}"]`)).toBeVisible({ timeout: 20_000 });
    // One of its events in the player.
    await events.locator(`[data-events-browser] [data-event-row="${eventsOfC[0].id}"]`).click();
    await expect(events.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing', { timeout: 15_000 });

    await page.goto(`${fixture.origin}/settings/cameras`);
    await settingsRow(page, C).locator('[data-remove-camera]').click();
    const dialog = page.getByRole('dialog', { name: 'Remove Camera 3?' });
    await expect(dialog.locator('[data-dialog-cancel]')).toBeFocused();
    await expect(dialog.locator('[data-remove-state]')).toHaveAttribute('data-remove-state', 'counted', { timeout: 15_000 });
    await expect(dialog.locator('[data-count-line="footage"]')).toHaveText(/^\S.* of footage, .+ \(\d[\d.,]* (MB|GB)\)$/);
    await expect(dialog.locator('[data-count-line="events"]')).toHaveText(/^(1 event on .+, with its pictures|[\d,]+ events, .+, with their pictures)$/);
    await expect(dialog.locator('[data-count-line="settings"]')).toHaveText('Its zones, masks and settings');
    await expect(dialog.locator('[data-count-line="lower-bound"]')).toHaveCount(0);
    await expect(dialog).toContainText('To keep its events and footage, disable it instead.');
    await dialog.locator('[data-remove-confirm]').click();
    await expect(page.locator('[data-cameras-toast-shown]')).toHaveText('Camera 3 was removed. Its footage and events are being deleted.', { timeout: 15_000 });
    await expect(dialog).toHaveCount(0);
    // Its row stays greyed with its progress until the removal is complete, then goes.
    const removing = settingsRow(page, C);
    if (await removing.count()) await expect(removing.locator('[data-removal-lines] li').first()).toHaveText(REMOVING);
    fixture.cameras.splice(fixture.cameras.findIndex((camera) => camera.id === C), 1);

    // The timeline: its row goes at once, and the batch held with the camera in it is either cancelled (the rows
    // changed first: a reply for rows that have changed is not wanted) or answered 404 and dropped (the 404 first;
    // which wins is a race, and the loader's unit tests cover both). Either way it is asked again without the camera.
    release();
    await expect.poll(() => overviewRows(timeline)).not.toContain(C);
    await expect.poll(() => batches.some((batch) => batch.cameras.includes(C) && (batch.status === 404 || batch.status === 'cancelled')), { timeout: 15_000 }).toBe(true);
    await expect.poll(() => batches.some((batch) => !batch.cameras.includes(C) && batch.status === 200), { timeout: 15_000 }).toBe(true);
    await expect.poll(() => timeline.evaluate(() => (window as TestWindow).swOverview?.().failed ?? null)).toEqual([]);
    await expect(timeline.locator(`a.tile[data-camera="${C}"]`)).toHaveCount(0);
    // The open events list: its rows gone without a reload, and not offered in the checklist.
    for (const event of eventsOfC) await expect(events.locator(`[data-event-row="${event.id}"]`)).toHaveCount(0, { timeout: 15_000 });
    // The player on its event: "This event isn't available", and Enter opens nothing.
    await expect(events.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'missing', { timeout: 15_000 });
    await expect(events.locator('[data-player-missing]')).toContainText('This event isn’t available');
    const listAddress = events.url();
    await events.locator('body').press('Enter');
    await events.waitForTimeout(500);
    expect(events.url()).toBe(listAddress);
    await events.locator('[data-open-filters]').click();
    await expect(events.locator(`[data-camera-option="${C}"]`)).toHaveCount(0);
    await events.keyboard.press('Escape');
    // The camera list, and a link to it.
    await page.goto(`${fixture.origin}/camera/${A}`);
    await page.locator('[data-switcher-button]').click();
    await expect(page.locator(`[data-switcher-row="${C}"]`)).toHaveCount(0);
    await page.keyboard.press('Escape');
    await page.goto(`${fixture.origin}/camera/${C}`);
    await expect(page.getByRole('heading', { level: 1, name: 'This camera isn’t on this server' })).toBeVisible({ timeout: 15_000 });
    // A cold link to one of its events.
    await page.goto(`${fixture.origin}/camera/${C}?ev=${eventsOfC[0].id}`);
    await expect(page.getByRole('heading', { level: 1, name: 'This event isn’t available' })).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-state', 'event-missing');
    await policy('after the removal');
    await timelinePolicy('the timeline after the removal');
    await eventsPolicy('the events list after the removal');
  });

  test('a removal that waits for a location away: the dialog says what it can’t count, and the progress lines read the same after a reload', async ({ context, page, browserName }) => {
    test.setTimeout(180_000);
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);
    await fixture.footageAway(true);
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await settingsRow(page, awayRemoved).locator('[data-remove-camera]').click();
      const dialog = page.getByRole('dialog', { name: 'Remove Camera 5?' });
      await expect(dialog.locator('[data-remove-state]')).toHaveAttribute('data-remove-state', 'counted', { timeout: 15_000 });
      await expect(dialog.locator('[data-count-line="footage"]')).toHaveText(/^(At least .+|No footage counted)$/);
      await expect(dialog.locator('[data-count-line="lower-bound"]').first()).toHaveText(`Footage on “${LOCATION}” can’t be counted because the drive isn’t connected. It will be deleted when it’s back.`);
      await dialog.locator('[data-remove-confirm]').click();
      await expect(page.locator('[data-cameras-toast-shown]')).toHaveText(`Camera 5 was removed. Footage on “${LOCATION}” will be deleted when that drive is connected.`, { timeout: 15_000 });
      fixture.cameras.splice(fixture.cameras.findIndex((camera) => camera.id === awayRemoved), 1);
      const lines = settingsRow(page, awayRemoved).locator('[data-removal-lines] li');
      const expected = [REMOVING, `“${LOCATION}”: its footage will be deleted when the drive is connected.`];
      await expect(settingsRow(page, awayRemoved)).toHaveAttribute('data-removing', '');
      await expect(lines.filter({ hasText: LOCATION })).toHaveText(expected.slice(1));
      await expect(lines.first()).toHaveText(REMOVING);
      // The removal line once.
      await expect(lines.filter({ hasText: REMOVING })).toHaveCount(1);
      // Read from the `removal` entry: the same after a reload.
      await page.reload();
      await expect(lines.first()).toHaveText(REMOVING, { timeout: 15_000 });
      await expect(lines.filter({ hasText: LOCATION })).toHaveText(expected.slice(1));
      await expect(lines.filter({ hasText: REMOVING })).toHaveCount(1);
      await expect(settingsRow(page, awayRemoved).locator('[data-state-control], [data-remove-camera]')).toHaveCount(0);
      await policy('a removal waiting');
    } finally {
      await fixture.footageAway(false);
    }
    // Back: the waiting line goes as the footage is deleted there.
    await expect(settingsRow(page, awayRemoved).locator('[data-removal-lines] li', { hasText: 'will be deleted when the drive is connected' })).toHaveCount(0, { timeout: 60_000 });
  });

  test('lost answers: a state change says it couldn’t confirm until the camera is read again, and a removal’s retry gets the receipt', async ({ context, page, browserName }) => {
    test.setTimeout(240_000);
    await open(context, page);
    // The page's reads answered 503 on purpose, and the removal's retry cut off on purpose.
    const policy = await watch(page, browserName, fixture.origin, [/status of 503/, /status of 404/, /ERR_CONNECTION_RESET|connection was lost|connection was reset/i]);
    const mirror = await holdableMirror(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(stateControl(page, B)).toHaveAttribute('data-state', 'active');
      // The mirror held, so only the page's own read can show the change; its first read answers 503.
      const reads = await unavailableOnce(page, B);
      mirror.hold();
      await fixture.loseNextResponse();
      await stateControl(page, B).locator('[data-state-option="hidden"]').click();
      const line = page.locator(`[data-settings-camera="${B}"] [data-state-line]`);
      await expect(line).toHaveAttribute('data-state-line', 'unconfirmed', { timeout: 20_000 });
      await expect(line).toHaveText('Couldn’t confirm the change. Check the camera’s state.');
      // The 503 is no read: the line stays, and the row still shows the state last seen.
      await expect.poll(() => reads.refused, { timeout: 15_000 }).toBe(1);
      await expect(line).toHaveAttribute('data-state-line', 'unconfirmed');
      await expect(stateControl(page, B)).toHaveAttribute('data-state', 'active');
      await expect(settingsRow(page, B)).toHaveAttribute('data-state', 'active');
      // The next read finds the change committed: the row shows it and the line goes, the mirror still held.
      await expect(line).toHaveCount(0, { timeout: 15_000 });
      expect(reads.passed).toBeGreaterThanOrEqual(1);
      await expect(stateControl(page, B)).toHaveAttribute('data-state', 'hidden');
      await expect(settingsRow(page, B)).toHaveAttribute('data-state', 'hidden');
      expect(await serverState(B)).toBe('hidden');
      mirror.release();
      await expect(settingsRow(page, B)).toHaveAttribute('data-state', 'hidden');
    } finally {
      mirror.release();
      await fixture.setCameraState(B, 'active');
    }
    await expect(stateControl(page, B)).toHaveAttribute('data-state', 'active', { timeout: 15_000 });

    // A removal neither of whose answers comes (the first lost after it committed, the retry cut off): the row says
    // it couldn't confirm; with the mirror held, the page's first read answers 503 (no read, the line stays) and the
    // next finds the camera gone, so the row shows it removed.
    const unanswered = await fixture.addCamera('Camera 8', await fixture.silentEndpoint(), 'off');
    await expect(settingsRow(page, unanswered.id)).toBeVisible({ timeout: 15_000 });
    const removalReads = await unavailableOnce(page, unanswered.id);
    let sent = 0;
    await page.route(`**/v0/cameras/${unanswered.id}/remove`, async (route) => {
      sent++;
      if (sent === 1) return route.fallback();
      return route.abort('connectionreset');
    });
    await settingsRow(page, unanswered.id).locator('[data-remove-camera]').click();
    const unansweredDialog = page.getByRole('dialog', { name: 'Remove Camera 8?' });
    await expect(unansweredDialog.locator('[data-remove-state]')).toHaveAttribute('data-remove-state', 'counted', { timeout: 15_000 });
    mirror.hold();
    try {
      await fixture.loseNextResponse();
      await unansweredDialog.locator('[data-remove-confirm]').click();
      const rowLine = settingsRow(page, unanswered.id).locator('[data-row-line]');
      await expect(rowLine).toHaveAttribute('data-row-line', 'removal-unconfirmed', { timeout: 30_000 });
      expect(sent).toBe(2);
      await expect.poll(() => removalReads.refused, { timeout: 15_000 }).toBe(1);
      await expect(rowLine).toHaveAttribute('data-row-line', 'removal-unconfirmed');
      await expect(settingsRow(page, unanswered.id).locator('[data-remove-camera]')).toHaveCount(1);
      // The next read: 404, the camera is gone. The row shows it removed, once, with no controls.
      await expect(settingsRow(page, unanswered.id)).toHaveAttribute('data-removing', '', { timeout: 15_000 });
      await expect(settingsRow(page, unanswered.id).locator('[data-removal-lines] li')).toHaveText([REMOVING]);
      await expect(settingsRow(page, unanswered.id).locator('[data-state-control], [data-remove-camera], [data-row-line]')).toHaveCount(0);
    } finally {
      mirror.release();
    }
    fixture.cameras.splice(fixture.cameras.indexOf(unanswered), 1);
    // The mirror let go: its removal entry takes over the row (or the removal is already complete and the row gone),
    // the removal line still once.
    await expect.poll(() => settingsRow(page, unanswered.id).locator('[data-removal-lines] li', { hasText: REMOVING }).count()).toBeLessThanOrEqual(1);
    await expect(settingsRow(page, unanswered.id).locator('[data-state-control]')).toHaveCount(0);

    const extra = await fixture.addCamera('Camera 6', await fixture.silentEndpoint(), 'off');
    await expect(settingsRow(page, extra.id)).toBeVisible({ timeout: 15_000 });
    const posts: { key: string | null; match: string | null }[] = [];
    page.on('request', (request) => {
      if (request.method() === 'POST' && new URL(request.url()).pathname === `/v0/cameras/${extra.id}/remove`) {
        posts.push({ key: request.headers()['idempotency-key'] ?? null, match: request.headers()['if-match'] ?? null });
      }
    });
    await settingsRow(page, extra.id).locator('[data-remove-camera]').click();
    const dialog = page.getByRole('dialog', { name: 'Remove Camera 6?' });
    await expect(dialog.locator('[data-remove-state]')).toHaveAttribute('data-remove-state', 'counted', { timeout: 15_000 });
    await fixture.loseNextResponse();
    await dialog.locator('[data-remove-confirm]').click();
    await expect(dialog.locator('[data-remove-confirm]')).toHaveText('Removing…');
    await expect(page.locator('[data-cameras-toast-shown]')).toHaveText('Camera 6 was removed. Its footage and events are being deleted.', { timeout: 30_000 });
    fixture.cameras.splice(fixture.cameras.indexOf(extra), 1);
    expect(posts).toHaveLength(2);
    expect(posts[0].key).toBeTruthy();
    expect(posts[1]).toEqual(posts[0]);
    expect(posts[0].match).toMatch(/^"\d+"$/);
    await policy('after the lost answers');
  });

  test('renamed between the count and the click: the figures are counted again, and Remove sends only the version it counted', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);
    const extra = await fixture.addCamera('Camera 7', await fixture.silentEndpoint(), 'off');
    // What the page asks, in order, with the rename between: each count, and each removal with its If-Match and answer.
    const log: string[] = [];
    page.on('request', (request) => {
      if (request.method() === 'GET' && new URL(request.url()).pathname === `/v0/cameras/${extra.id}/removal`) log.push('count');
    });
    page.on('response', (response) => {
      const request = response.request();
      if (request.method() === 'POST' && new URL(request.url()).pathname === `/v0/cameras/${extra.id}/remove`) {
        log.push(`remove ${request.headers()['if-match']} ${response.status()}`);
      }
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(settingsRow(page, extra.id)).toBeVisible({ timeout: 15_000 });
    await settingsRow(page, extra.id).locator('[data-remove-camera]').click();
    const dialog = page.getByRole('dialog');
    await expect(dialog.locator('[data-remove-state]')).toHaveAttribute('data-remove-state', 'counted', { timeout: 15_000 });
    expect(log).toEqual(['count']);

    // Renamed elsewhere with the dialog open: the mirror delivers the new version, the figures are out of date and
    // counted again, and Remove waits for that count.
    log.push('renamed');
    await fixture.updateCamera(fixture.cameras.indexOf(extra), { name: 'Camera 7, renamed' });
    const renamed = (await fixture.api<Item_for_Camera>('GET', '/cameras/' + extra.id)).etag;
    await expect(dialog.locator('[data-remove-notice]')).toHaveText('This camera was changed somewhere else. Here are the current numbers.', { timeout: 15_000 });
    await expect(dialog.locator('[data-remove-state]')).toHaveAttribute('data-remove-state', 'counted', { timeout: 15_000 });
    await dialog.locator('[data-remove-confirm]').click();
    await expect(page.locator('[data-cameras-toast-shown]')).toHaveText(/^Camera 7(, renamed)? was removed\. Its footage and events are being deleted\.\s*$/, { timeout: 15_000 });
    fixture.cameras.splice(fixture.cameras.indexOf(extra), 1);
    // One removal, sent after the count that followed the rename, with the renamed version.
    expect(log).toEqual(['count', 'renamed', 'count', `remove ${renamed} 200`]);
    await policy('after the removal');
  });

  test('a camera hidden while the camera list is open: it moves under the Hidden heading without its number, and keeps the highlight', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);
    try {
      await page.goto(`${fixture.origin}/camera/${A}`);
      await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
      await page.locator('[data-switcher-button]').click();
      const row = page.locator(`[data-switcher-row="${B}"]`);
      await expect(row.locator('.key')).toHaveText(/^\d$/);
      // The highlight onto Camera 2 with the keys.
      await page.keyboard.press('Home');
      for (let i = 0; i < 10 && (await row.getAttribute('aria-selected')) !== 'true'; i++) await page.keyboard.press('ArrowDown');
      await expect(row).toHaveAttribute('aria-selected', 'true');

      await fixture.setCameraState(B, 'hidden');
      await expect(row.locator('.key')).toHaveText('', { timeout: 15_000 });
      const order = await page.locator('[data-switcher-row], [data-switcher-group="hidden"]').evaluateAll((items) =>
        items.map((item) => item.getAttribute('data-switcher-row') ?? 'Hidden from the grid'));
      expect(order.indexOf(B)).toBeGreaterThan(order.indexOf('Hidden from the grid'));
      expect(order.indexOf('Hidden from the grid')).toBeGreaterThan(order.indexOf(A));
      await expect(row).toHaveAttribute('aria-selected', 'true');
      await expect(page.locator('[data-switcher-row][aria-selected="true"]')).toHaveCount(1);
      // Enter opens the camera highlighted.
      await page.keyboard.press('Enter');
      await expect(page).toHaveURL(new RegExp(`/camera/${B}(\\?|$)`), { timeout: 15_000 });
      await policy('after the switch');
    } finally {
      await fixture.setCameraState(B, 'active');
    }
  });

  test('an event of a Disabled camera: its picture is asked for at the width its box needs, and the server’s main-stream rendition replaces the snapshot’s own', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    test.skip(!eventOfA.snapshot, 'Camera 1’s event has no snapshot');
    const info = (await fixture.api<Info>('GET', '/info')).value;
    expect(info.capabilities).toContain('snapshots.main');
    await open(context, page);
    const policy = await watch(page, browserName, fixture.origin);
    // What the page asked for each snapshot, and what the server said each picture was.
    const answers: { id: string; width: number; crop: boolean; rendition: string | null }[] = [];
    page.on('response', (response) => {
      const url = new URL(response.url());
      const match = /^\/v0\/snapshots\/([^/]+)$/.exec(url.pathname);
      if (!match || response.status() !== 200) return;
      answers.push({
        id: decodeURIComponent(match[1]),
        width: Number(url.searchParams.get('width')),
        crop: url.searchParams.has('crop'),
        rendition: response.headers()['x-snapshot-rendition'] ?? null,
      });
    });
    const id = eventOfA.snapshot!.id;
    try {
      await fixture.setCameraState(A, 'disabled');
      await page.goto(`${fixture.origin}/camera/${A}?ev=${eventOfA.id}`);
      await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', 'picture', { timeout: 30_000 });
      // The picture's box is 800 CSS px wide or less here (1440 × 900, half the window's height at 16:9), more than
      // the snapshot's own 640: the ask is past it, on a step of 320, at most 1920.
      await expect.poll(() => answers.filter((a) => a.id === id && !a.crop).length, { timeout: 15_000 }).toBeGreaterThan(0);
      const asked = answers.find((a) => a.id === id && !a.crop)!;
      expect(asked.width).toBeGreaterThan(640);
      expect(asked.width).toBeLessThanOrEqual(1920);
      expect(asked.width % 320).toBe(0);
      // The rendition is made from the camera's 4K main stream: served at once or within the page's own asks again.
      await expect.poll(() => answers.some((a) => a.id === id && a.rendition === 'main'), { timeout: 60_000 }).toBe(true);
      await expect(page.locator('[data-event-snapshot] [data-still-canvas]')).toHaveAttribute('data-still-drawn', 'true');
      const widths = (await fixture.api<IncidentItem>('GET', `/incidents/${eventOfA.id}`)).value.snapshot!.widths;
      expect(widths).toEqual([320, 640, 1920]);
      // The events browser's rows keep the stored widths they fit.
      await page.goto(`${fixture.origin}/events`);
      await expect(page.locator(`[data-event-row="${eventOfA.id}"]`)).toBeVisible({ timeout: 20_000 });
      await page.waitForTimeout(1_000);
      const rows = answers.slice(answers.findIndex((a) => a.rendition === 'main') + 1);
      expect(rows.every((a) => a.width <= 640), JSON.stringify(rows)).toBe(true);
      await policy('after the rendition');
    } finally {
      await fixture.setCameraState(A, 'active');
    }
  });

  test('an event of a Disabled camera: a rendition being made is asked for again after a failed ask, and the new picture is drawn', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    test.skip(!eventOfA.snapshot, 'Camera 1’s event has no snapshot');
    await open(context, page);
    // The 503 below is answered on purpose.
    const policy = await watch(page, browserName, fixture.origin, [/status of 503/]);
    const id = eventOfA.snapshot!.id;
    // The page's asks past the snapshot's own 640: the first answered with the snapshot's own picture as still being
    // made, the second with a 503, and the rest by the server, which serves the rendition.
    const asked: string[] = [];
    await page.route('**/v0/snapshots/*', async (route) => {
      const url = new URL(route.request().url());
      if (decodeURIComponent(url.pathname.split('/').pop()!) !== id || url.searchParams.has('crop') || Number(url.searchParams.get('width')) <= 640) return route.fallback();
      asked.push(`${asked.length}`);
      if (asked.length === 1) {
        const own = new URL(url);
        own.searchParams.set('width', '640');
        const response = await route.fetch({ url: own.toString() });
        return route.fulfill({ response, headers: { ...response.headers(), 'x-snapshot-rendition': 'pending', 'cache-control': 'private, no-cache' } });
      }
      if (asked.length === 2) return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Not now' }) });
      return route.fallback();
    });
    const drawn = () => page.evaluate(() => (window as unknown as { swEventSnapshot?: { width: number; pending: boolean } }).swEventSnapshot ?? null);
    try {
      await fixture.setCameraState(A, 'disabled');
      await page.goto(`${fixture.origin}/camera/${A}?ev=${eventOfA.id}`);
      await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', 'picture', { timeout: 30_000 });
      // The snapshot's own picture first, being made; then the 503, which keeps it on screen.
      await expect.poll(drawn, { timeout: 15_000 }).toEqual({ width: 640, pending: true });
      await expect.poll(() => asked.length, { timeout: 15_000 }).toBeGreaterThanOrEqual(2);
      await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', 'picture');
      // Asked again after it, the server's rendition is drawn in its place.
      await expect.poll(() => asked.length, { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
      await expect.poll(async () => (await drawn())?.width, { timeout: 30_000 }).toBe(1920);
      await policy('after the rendition was drawn');
    } finally {
      await page.unroute('**/v0/snapshots/*');
      await fixture.setCameraState(A, 'active');
    }
  });

  test('an event of a Disabled camera: resizing during a held rendition retry keeps the remaining retries and draws the rendition at the new width', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    test.skip(!eventOfA.snapshot, 'Camera 1’s event has no snapshot');
    await open(context, page);
    await page.addInitScript(() => {
      Object.defineProperty(window, 'devicePixelRatio', { get: () => 2, configurable: true });
    });
    await page.setViewportSize({ width: 1440, height: 1100 });
    const policy = await watch(page, browserName, fixture.origin);
    const id = eventOfA.snapshot!.id;
    // Earlier tests in this file may already have generated and stored the 1920 rendition on the shared fixture
    // server; present the event as still holding only its own `[320, 640]` widths so resizing changes `ask` from 1920
    // to 960 deterministically.
    await page.route(`**/v0/incidents/${eventOfA.id}`, async (route) => {
      const response = await route.fetch();
      if (response.status() !== 200) return route.fulfill({ response });
      const body = await response.json() as IncidentItem;
      if (body.snapshot) body.snapshot.widths = [320, 640];
      return route.fulfill({ response, json: body });
    });
    const widthsAsked: number[] = [];
    let heldSeen!: () => void;
    const retryHeld = new Promise<void>((resolve) => { heldSeen = resolve; });
    let releaseHeld!: () => void;
    const heldGate = new Promise<void>((resolve) => { releaseHeld = resolve; });
    let resizedAsk = 0;
    await page.route('**/v0/snapshots/*', async (route) => {
      const url = new URL(route.request().url());
      const width = Number(url.searchParams.get('width'));
      if (decodeURIComponent(url.pathname.split('/').pop()!) !== id || url.searchParams.has('crop') || width <= 640) return route.fallback();
      widthsAsked.push(width);
      const n = widthsAsked.length;
      if (n === 1) {
        const own = new URL(url);
        own.searchParams.set('width', '640');
        const response = await route.fetch({ url: own.toString() });
        return route.fulfill({ response, headers: { ...response.headers(), 'x-snapshot-rendition': 'pending', 'cache-control': 'private, no-cache' } });
      }
      if (n === 2) {
        heldSeen();
        await heldGate;
        return route.fallback();
      }
      resizedAsk++;
      if (resizedAsk === 1) {
        const own = new URL(url);
        own.searchParams.set('width', '640');
        const response = await route.fetch({ url: own.toString() });
        return route.fulfill({ response, headers: { ...response.headers(), 'x-snapshot-rendition': 'pending', 'cache-control': 'private, no-cache' } });
      }
      return route.fallback();
    });
    const drawn = () => page.evaluate(() => (window as unknown as { swEventSnapshot?: { width: number; pending: boolean } }).swEventSnapshot ?? null);
    try {
      await fixture.setCameraState(A, 'disabled');
      await page.goto(`${fixture.origin}/camera/${A}?ev=${eventOfA.id}`);
      await expect(page.locator('[data-disabled-event]')).toHaveAttribute('data-disabled-event', 'picture', { timeout: 30_000 });
      await expect.poll(drawn, { timeout: 15_000 }).toEqual({ width: 640, pending: true });
      expect(widthsAsked[0]).toBe(1920);
      // Wait for the timed retry at 1920 to be in flight and held, then resize so the needed width drops to 960.
      await retryHeld;
      await page.setViewportSize({ width: 1000, height: 520 });
      // Release the superseded 1920 retry; the component must ask again at 960 and keep its remaining retry budget
      // until the rendition arrives and is drawn.
      releaseHeld();
      await expect.poll(() => widthsAsked.slice(2), { timeout: 15_000 }).toContain(960);
      await expect.poll(() => resizedAsk, { timeout: 20_000 }).toBeGreaterThanOrEqual(2);
      await expect.poll(async () => (await drawn())?.width, { timeout: 30_000 }).toBe(1920);
      await policy('after resizing during a held retry');
    } finally {
      releaseHeld();
      await page.unroute(`**/v0/incidents/${eventOfA.id}`);
      await page.unroute('**/v0/snapshots/*');
      await fixture.setCameraState(A, 'active');
    }
  });
});
