import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Locator, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera, Item_for_Viewing, Viewing } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// Plain motion: the server's Viewing (`/viewing.plain_motion`, `plain_motion_tiles`) as every screen
// follows it, its controls (in Settings → Viewing), and the events screens' states. Against a loopback
// fixture server with the fake detector (`SW_TEST_ANALYSIS`): a scripted box with confidence 0.05 is below the
// tracker's floor, so the server sees it only as motion and makes a plain motion incident, as the server's own tests
// do; a box at 0.9 is a person. Every context goes through useLoopbackApp before its first page, and every browser is
// the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. No picture or screenshot is taken:
// assertions read the address, the DOM, computed styles and the page's readouts (with its diagnostics switch on).

const S = 1_000_000;

type TestWindow = Window & {
  swDiagnostics?: boolean;
  __cspViolations?: string[];
  __sameDocument?: boolean;
  swEventsBrowser?: () => { rows: number; loading: boolean; complete: boolean };
  swCameraTimeline?: () => { daysLoaded: number; events: { trackEvents: number; motionTicks: number; plainMotion: string; listRows: number } };
  swGridActivity?: () => { known: boolean; open: number; recentMotion: number; lit: number };
  swGridPictures?: () => { cameras: Record<string, { pictured: boolean }> };
};

/** A box across the picture for `seconds` from `fromUs`: a person at 0.9, plain motion at 0.05. */
function box(fromUs: number, seconds: number, confidence: number, y = 0.35): ScriptedBox {
  return { from_us: fromUs, to_us: fromUs + seconds * S, from: [0.15, y, 0.14, 0.3], to: [0.7, y, 0.14, 0.3], confidence };
}

/** WebKit's message when a socket is closed while it still connects, which it sometimes logs without the socket's URL. */
const SOCKET_CLOSED_EARLY = /WebSocket is closed before the connection is established/;

/**
 * Collects content-policy violations, page errors and console errors, and turns the page's diagnostics switch on. Its
 * `teardown(run)` allows WebKit's early-close message, with or without a URL, only while `run` leaves a camera view
 * whose media sockets may still be connecting, as `events-browser.spec.ts` does for the same teardown.
 */
async function watch(page: Page, allowed: readonly RegExp[] = []) {
  const errors: string[] = [];
  let tearingDown = false;
  page.on('console', (message) => {
    if (message.type() !== 'error' || allowed.some((pattern) => pattern.test(message.text()))) return;
    if (tearingDown && SOCKET_CLOSED_EARLY.test(message.text())) return;
    errors.push(message.text());
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    w.swDiagnostics = true;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const check = async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0 });
    expect(errors, where).toEqual([]);
  };
  return Object.assign(check, {
    async teardown(run: () => Promise<unknown>) {
      tearingDown = true;
      try { await run(); } finally { tearingDown = false; }
    },
  });
}

/** Marks the document, so a later check can tell that nothing reloaded it. */
const markDocument = (page: Page) => page.evaluate(() => { (window as TestWindow).__sameDocument = true; });
const sameDocument = (page: Page) => page.evaluate(() => (window as TestWindow).__sameDocument === true);

const rows = (page: Page) => page.locator('[data-events-browser] [data-event-row]');
const motionChip = (page: Page) => page.locator('[data-filter-bar] [data-class-chip="motion"]');
const rowTitles = (page: Page) => rows(page).evaluateAll((els) => els.map((el) => el.querySelector('[data-row-headline]')?.textContent?.replace(/\s+/g, ' ').trim() ?? ''));

test.describe('plain motion', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camera: string;
  let person: IncidentItem;
  let motion: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camera = fixture.cameras[0].id;
    // Short pre-roll and post-roll, so an incident ends a few seconds after its last sighting.
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${camera}`);
    const main = [
      ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
      { key: 'pre_roll_us', value: 2 * S },
      { key: 'post_roll_us', value: 3 * S },
    ];
    await fixture.api('PUT', `/cameras/${camera}`, { ...current.value.value, settings: { main, sub: current.value.value.settings.sub } },
      { 'If-Match': current.etag ?? '' });
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.failDetectorLoad(false);
    await fixture?.close();
  });

  /** Replaces Viewing through the API, as another admin's device would. */
  async function setViewing(change: Partial<Viewing>) {
    const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    const value = { ...current.value.value, ...change };
    await fixture.api('PUT', '/viewing', value, { 'If-Match': current.etag ?? '' });
    return value;
  }

  async function incidents(kind: 'object' | 'motion') {
    return (await fixture.api<IncidentPage>('GET', `/incidents?kinds=${kind}&order=desc&limit=50`)).value.items;
  }

  async function open(context: BrowserContext, page: Page, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize({ width: 1440, height: 900 });
  }

  async function listSettled(page: Page, count: number) {
    await expect.poll(async () => {
      const r = await page.evaluate(() => (window as TestWindow).swEventsBrowser?.() ?? null);
      return r !== null && !r.loading && r.complete && r.rows === count;
    }, { timeout: 20_000, message: `the list did not settle at ${count} rows` }).toBe(true);
  }

  test('with no events yet, the empty list says so in words that hold for each setting, and nothing is selected', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await setViewing({ plain_motion: 'faint' });
    await page.goto(`${fixture.origin}/events`);
    const empty = page.locator('[data-events-empty="no-events"]');
    // Today with nothing in all 30 days is "No events yet", not "Nothing matches".
    await expect(empty).toHaveText('No events yet. Events appear when a camera sees a person, a vehicle or an animal. Recording runs either way.', { timeout: 15_000 });
    await expect(page.locator('[data-player-empty]')).toContainText('Pick an event to play it here');
    await markDocument(page);
    await setViewing({ plain_motion: 'listed' });
    await expect(empty).toHaveText('No events yet. Events appear when a camera sees a person, a vehicle, an animal or other movement. Recording runs either way.');
    await setViewing({ plain_motion: 'hidden' });
    await expect(empty).toHaveText('No events yet. Events appear when a camera sees a person, a vehicle or an animal. Recording runs either way.');
    expect(await sameDocument(page)).toBe(true);
    await page.goto(`${fixture.origin}/events?days=all`);
    await expect(empty).toBeVisible({ timeout: 15_000 });
    await policy('no events yet');
  });

  test('changing /viewing.plain_motion changes the Events rows, the Motion chip, the tab count and the track ticks at once', async ({ context, page }) => {
    test.setTimeout(300_000);
    // A person, then plain motion 70 s later: two incidents a minute apart by activity, so two rows.
    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 3 * S;
    await fixture.scriptAnalysis([box(base, 3, 0.9), box(base + 70 * S, 4, 0.05)]);
    await expect.poll(async () => (await incidents('motion')).filter((item) => item.end_us != null).length,
      { timeout: 180_000, message: 'a closed plain motion incident' }).toBeGreaterThanOrEqual(1);
    await expect.poll(async () => (await incidents('object')).filter((item) => item.end_us != null).length,
      { timeout: 30_000, message: 'a closed person incident' }).toBeGreaterThanOrEqual(1);
    await fixture.scriptAnalysis([]);
    [person] = await incidents('object');
    [motion] = await incidents('motion');
    expect(motion.classes).toEqual([]);
    expect(motion.activity_start_us - person.activity_end_us).toBeGreaterThan(60 * S);

    await open(context, page);
    const policy = await watch(page);
    await setViewing({ plain_motion: 'faint' });
    await page.goto(`${fixture.origin}/events`);
    await listSettled(page, 1);
    await markDocument(page);
    // Faint: the person only, no Motion chip, and the tab counts objects.
    expect(await rows(page).evaluateAll((els) => els.map((el) => el.getAttribute('data-event-row')))).toEqual([person.id]);
    await expect(motionChip(page)).toHaveCount(0);
    await expect(page.locator('[data-events-today]').first()).toHaveText('1', { timeout: 15_000 });
    await expect(page.locator('[data-events-summary]')).toHaveText('1 · people, vehicles and animals · All cameras · Today');

    // Listed, from another device: the motion row and the chip appear without a reload.
    await setViewing({ plain_motion: 'listed' });
    await listSettled(page, 2);
    expect(await rowTitles(page)).toEqual(['Motion', 'Person']);
    await expect(motionChip(page)).toHaveText('Motion');
    await expect(page.locator('[data-events-today]').first()).toHaveText('2', { timeout: 15_000 });
    await expect(page.locator('[data-events-summary]')).toHaveText('2 · people, vehicles, animals and motion · All cameras · Today', { timeout: 15_000 });

    // The chip lists motion alone, and takes turns with the class chips.
    await motionChip(page).click();
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=motion`);
    await listSettled(page, 1);
    expect(await rowTitles(page)).toEqual(['Motion']);
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'true');
    await page.locator('[data-filter-bar] [data-class-chip="person"]').click();
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=person`);
    await listSettled(page, 1);
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'false');
    await page.locator('body').press('m');
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=motion`);
    await listSettled(page, 1);

    // Hidden: the chip goes, the address loses it, and the list is the person again.
    await setViewing({ plain_motion: 'hidden' });
    await expect(motionChip(page)).toHaveCount(0);
    await expect(page).toHaveURL(`${fixture.origin}/events`);
    await listSettled(page, 1);
    expect(await rowTitles(page)).toEqual(['Person']);
    await expect(page.locator('[data-events-today]').first()).toHaveText('1', { timeout: 15_000 });
    expect(await sameDocument(page)).toBe(true);

    // The camera page: its track has a faint tick for the motion with faint and listed and none with hidden, and its
    // events list (the panel) lists the motion only with listed.
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
    const cameraView = () => page.evaluate(() => {
      const t = (window as TestWindow).swCameraTimeline?.();
      return t && t.daysLoaded >= 1 ? { setting: t.events.plainMotion, ticks: t.events.motionTicks, marks: t.events.trackEvents - t.events.motionTicks, rows: t.events.listRows } : null;
    });
    await expect.poll(cameraView, { timeout: 30_000 }).toEqual({ setting: 'hidden', ticks: 0, marks: 1, rows: 1 });
    await markDocument(page);
    await setViewing({ plain_motion: 'faint' });
    await expect.poll(cameraView, { timeout: 15_000 }).toEqual({ setting: 'faint', ticks: 1, marks: 1, rows: 1 });
    await setViewing({ plain_motion: 'listed' });
    await expect.poll(cameraView, { timeout: 15_000 }).toEqual({ setting: 'listed', ticks: 1, marks: 1, rows: 2 });
    await expect(page.locator('[data-event-row] [data-row-headline]').first()).toHaveText('Motion');
    await setViewing({ plain_motion: 'hidden' });
    await expect.poll(cameraView, { timeout: 15_000 }).toEqual({ setting: 'hidden', ticks: 0, marks: 1, rows: 1 });
    expect(await sameDocument(page)).toBe(true);
    await setViewing({ plain_motion: 'faint' });
    await policy('after the settings changed');
  });

  test('the tile switch lights a tile for plain motion a moment after it, only when it is on, and an object on the camera wins', async ({ context, page }) => {
    test.setTimeout(300_000);
    await open(context, page);
    const policy = await watch(page);
    await setViewing({ plain_motion: 'faint', plain_motion_tiles: 'off' });
    await page.goto(`${fixture.origin}/`);
    const tile = page.locator(`a.tile[data-camera="${camera}"]`);
    await expect(tile).toHaveAttribute('data-tone', /.+/, { timeout: 15_000 });
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swGridActivity?.().known ?? false), { timeout: 15_000 }).toBe(true);
    const lit = () => tile.evaluate((el) => {
      const outline = el.querySelector<HTMLElement>('[data-activity-outline]');
      const chip = el.querySelector<HTMLElement>('[data-activity-chip]');
      const line = outline && getComputedStyle(outline);
      return {
        cls: el.getAttribute('data-activity'),
        outline: line && { colour: line.outlineColor, width: line.outlineWidth, offset: line.outlineOffset, halo: line.boxShadow },
        chip: chip && { text: chip.textContent?.trim(), colour: getComputedStyle(chip).color, caps: getComputedStyle(chip).textTransform },
        label: el.getAttribute('aria-label'),
      };
    });
    const held = () => page.evaluate(() => (window as TestWindow).swGridActivity?.().recentMotion ?? 0);
    // The server publishes plain motion once, already ended, a few seconds after the movement stops: scripts a sway
    // of `seconds`, and waits until its incident is in the server's list.
    const motionFor = async (seconds: number, also: ScriptedBox[] = []) => {
      const before = (await incidents('motion')).length;
      const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
      await fixture.scriptAnalysis([box(now + S, seconds, 0.05), ...also.map((b) => ({ ...b, from_us: now + b.from_us, to_us: now + b.to_us }))]);
      await expect.poll(async () => (await incidents('motion')).length, { timeout: 60_000, message: 'a new plain motion incident' }).toBeGreaterThan(before);
      return (await incidents('motion'))[0];
    };
    /** Nothing lit for 3 s after the incident arrived (the page reads it within a moment of the server's list). */
    const staysDark = async (where: string) => {
      for (let i = 0; i < 6; i++) {
        expect((await lit()).cls, where).toBeNull();
        await page.waitForTimeout(500);
      }
    };

    // Switch off: plain motion lights nothing.
    await motionFor(4);
    await staysDark('switch off');

    // On: the next plain motion lights the tile at once, quieter than an object's line, in the neutral motion colour,
    // with MOTION; it goes out 15 s after the movement stopped.
    await markDocument(page);
    await setViewing({ plain_motion_tiles: 'on' });
    const motion = await motionFor(4);
    await expect.poll(async () => (await lit()).cls, { timeout: 15_000 }).toBe('motion');
    expect(await lit()).toEqual({
      cls: 'motion',
      outline: { colour: 'rgba(242, 241, 238, 0.5)', width: '1px', offset: '-2px', halo: 'rgba(0, 0, 0, 0.55) 0px 0px 0px 3px inset' },
      chip: { text: 'Motion', colour: 'rgba(242, 241, 238, 0.5)', caps: 'uppercase' },
      label: `${fixture.cameras[0].name}, Live, Motion now`,
    });
    // The page hidden and shown again (the session and /info read again), and the switch turned
    // off and on, draw the grid again before the deadline; the motion is still kept, so the tile lights again.
    await page.evaluate(async () => {
      const show = (state: string) => {
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
        document.dispatchEvent(new Event('visibilitychange'));
      };
      show('hidden');
      await new Promise((done) => setTimeout(done, 300));
      show('visible');
      delete (document as { visibilityState?: string }).visibilityState;
    });
    await page.waitForTimeout(500);
    expect({ cls: (await lit()).cls, held: await held() }).toEqual({ cls: 'motion', held: 1 });
    await setViewing({ plain_motion_tiles: 'off' });
    await expect.poll(async () => (await lit()).cls, { timeout: 5_000 }).toBeNull();
    await setViewing({ plain_motion_tiles: 'on' });
    await expect.poll(async () => (await lit()).cls, { timeout: 5_000 }).toBe('motion');
    const lastLit = (await fixture.api<Info>('GET', '/info')).value.now_us;
    expect(lastLit - motion.activity_end_us).toBeLessThan(15 * S);
    await expect.poll(async () => (await lit()).cls, { timeout: 30_000 }).toBeNull();
    const after = (await fixture.api<Info>('GET', '/info')).value.now_us;
    expect(after - motion.activity_end_us).toBeGreaterThanOrEqual(15 * S);

    // Hidden lights nothing, even with the switch on.
    await setViewing({ plain_motion: 'hidden' });
    await motionFor(4);
    await staysDark('hidden');
    await setViewing({ plain_motion: 'faint' });

    // A person on the same camera a moment after the motion wins while the motion still lights.
    await motionFor(4, [box(11 * S, 40, 0.9, 0.05)]);
    await expect.poll(async () => ({ cls: (await lit()).cls, held: await held() }), { timeout: 30_000 }).toEqual({ cls: 'person', held: 1 });
    expect(await sameDocument(page)).toBe(true);

    // Everything ends: the tile goes out.
    await fixture.scriptAnalysis([]);
    await expect.poll(async () => (await lit()).cls, { timeout: 60_000 }).toBeNull();
    await setViewing({ plain_motion_tiles: 'off' });
    await expect.poll(() => page.evaluate(() => Object.values((window as TestWindow).swGridPictures?.().cameras ?? {}).some((c) => c.pictured)), { timeout: 30_000 }).toBe(true);
    await policy('after the tile switch');
  });

  test('an admin’s plain motion controls on Settings → Viewing save to /viewing, a 412 shows the current value, and a viewer does not see them', async ({ browser }) => {
    test.setTimeout(180_000);
    await setViewing({ plain_motion: 'faint', plain_motion_tiles: 'off' });
    const context = await browser.newContext();
    const page = await context.newPage();
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource.*(403|412|500)/]);
    // Settings → Viewing, with the page's own title.
    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect(page.getByRole('heading', { level: 1, name: 'Viewing' })).toBeVisible({ timeout: 15_000 });
    const viewingPage = page.locator('[data-settings-page="viewing"] [data-viewing-page]');
    await expect(viewingPage).toBeVisible();
    // The plain motion row: its three choices (the box rules' rows have a Hidden too).
    const section = viewingPage.locator('[data-settings-row="plain-motion"]');
    const radio = (value: string) => section.locator(`input[type="radio"][value="${value}"]`);
    const tiles = viewingPage.getByRole('switch', { name: 'Plain motion lights tiles', exact: true });
    const line = section.locator('[data-row-line]');
    await expect(radio('faint')).toBeChecked();
    await expect(tiles).not.toBeChecked();

    await section.getByRole('radio', { name: 'Listed', exact: true }).click();
    await expect.poll(async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion).toBe('listed');
    await expect(radio('listed')).toBeChecked();
    await tiles.click();
    await expect.poll(async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion_tiles).toBe('on');
    await expect(tiles).toBeChecked();
    // The other fields are kept as they were.
    expect((await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value).toMatchObject({ not_moving: 'faint', labels: 'class', tile_boxes: 'from_320' });

    // The server answers as a base viewing.v1 build would, with no tile field in GET or PUT, while
    // the mirror's item still has it at the same version. The PUT bodies follow the server's answers, not the mirror.
    const bodies: Record<string, unknown>[] = [];
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() === 'PUT') bodies.push(route.request().postDataJSON() as Record<string, unknown>);
      const response = await route.fetch();
      const json = await response.json() as { value?: Record<string, unknown> };
      if (json.value) {
        delete json.value.plain_motion_tiles;
        delete json.value.not_moving_labels;
        delete json.value.time_format;
      }
      await route.fulfill({ response, json });
    });
    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect(radio('listed')).toBeChecked({ timeout: 15_000 });
    await expect(radio('faint')).toBeEnabled();
    await expect(tiles).toHaveCount(0);
    await section.getByRole('radio', { name: 'Faint mark', exact: true }).click();
    await expect.poll(async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion).toBe('faint');
    await expect(radio('faint')).toBeEnabled();
    await section.getByRole('radio', { name: 'Listed', exact: true }).click();
    await expect.poll(async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion).toBe('listed');
    expect(bodies).toHaveLength(2);
    for (const body of bodies) expect(Object.keys(body).sort()).toEqual(['labels', 'not_moving', 'plain_motion', 'tile_boxes']);
    expect((await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion_tiles).toBe('on');
    await page.unroute('**/v0/viewing');
    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect(tiles).toBeChecked({ timeout: 15_000 });
    await expect(radio('listed')).toBeChecked();

    // Another device changed Viewing first: the page's write goes with a version that is no longer the server's.
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') return route.continue();
      await route.continue({ headers: { ...route.request().headers(), 'if-match': '"1"' } });
    });
    await section.getByRole('radio', { name: 'Hidden', exact: true }).click();
    // Through the settings writer: the field it changes is as the person saw it, so it is sent once more on the current
    // item; that is refused too, and the line says what the setting is.
    await expect(line).toHaveText(/Changed on another device a moment ago, to listed, so your change to hidden wasn’t made\.\s*Change to Hidden$/);
    await expect(radio('listed')).toBeChecked();
    expect((await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion).toBe('listed');
    await page.unroute('**/v0/viewing');

    // The read after the 412 fails too. The line says so and the controls wait, disabled, until a
    // read answers; then they show the server's value.
    let unreadable = true;
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() === 'PUT') return route.continue({ headers: { ...route.request().headers(), 'if-match': '"1"' } });
      if (unreadable) return route.fulfill({ status: 500, json: { type: 'about:blank', title: 'Internal error', status: 500 } });
      return route.continue();
    });
    await section.getByRole('radio', { name: 'Faint mark', exact: true }).click();
    await expect(line).toHaveText('Changed on another device a moment ago, so your change wasn’t made. The current setting couldn’t be read; try again in a moment.');
    await expect(radio('faint')).toBeDisabled();
    await expect(radio('listed')).toBeChecked();
    unreadable = false;
    await expect(line).toHaveText(/Changed on another device a moment ago, to listed, so your change to faint mark wasn’t made\.\s*Change to Faint Mark$/, { timeout: 10_000 });
    await expect(radio('faint')).toBeEnabled();
    await expect(radio('listed')).toBeChecked();
    expect((await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion).toBe('listed');
    await page.unroute('**/v0/viewing');

    // A save belongs to the Settings page. A 403 sends Settings to its access check (a read of
    // /session), and the controls say nothing themselves: what the check allows decides what the page shows.
    const sessionReads: string[] = [];
    const countSession = (request: { url(): string }) => { if (/\/v0\/session(\?|$)/.test(request.url())) sessionReads.push(request.url()); };
    page.on('request', countSession);
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') return route.continue();
      await route.fulfill({ status: 403, json: { code: 'forbidden', message: 'Admins only.' } });
    });
    await section.getByRole('radio', { name: 'Hidden', exact: true }).click();
    await expect.poll(() => sessionReads.length).toBeGreaterThan(0);
    await expect(radio('listed')).toBeChecked();
    await expect(radio('hidden')).toBeEnabled();
    await expect(line).toHaveCount(0);
    page.off('request', countSession);
    await page.unroute('**/v0/viewing');

    // A held PUT gets a 412 after leaving Viewing. Settings reports it without reading or retrying the write.
    let releasePut!: () => void;
    const held = new Promise<void>((done) => { releasePut = done; });
    let putSeen = false;
    const viewingReads: string[] = [];
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') {
        viewingReads.push(route.request().method());
        return route.continue();
      }
      putSeen = true;
      await held;
      await route.fulfill({ status: 412, json: { code: 'stale_version', message: 'Changed on another device.', current_version: 7 } }).catch(() => {});
    });
    await section.getByRole('radio', { name: 'Hidden', exact: true }).click();
    await expect.poll(() => putSeen).toBe(true);
    await page.locator('[data-settings-link="device"]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
    releasePut();
    await expect(page.locator('[data-settings-unsaved]')).toContainText("Viewing settings wasn't saved.");
    await page.waitForTimeout(2_500);
    expect(viewingReads).toEqual([]);
    expect((await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.plain_motion).toBe('listed');
    await page.unroute('**/v0/viewing');
    await policy('admin controls');
    await context.close();

    // A viewer has no Viewing page: its address leads to This device, without the controls.
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Viewer', grants: [{ camera_id: camera, live: true, playback: true }] });
    const viewerContext = await browser.newContext();
    const viewerPage = await viewerContext.newPage();
    await open(viewerContext, viewerPage, await fixture.sessionCookie(viewer));
    const viewerPolicy = await watch(viewerPage);
    await viewerPage.goto(`${fixture.origin}/settings/viewing`);
    await expect(viewerPage).toHaveURL(`${fixture.origin}/settings/device`, { timeout: 15_000 });
    await expect(viewerPage.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await expect(viewerPage.locator('[data-settings-link="viewing"]')).toHaveCount(0);
    await expect(viewerPage.locator('[data-viewing-page]')).toHaveCount(0);
    await viewerPolicy('viewer settings');
    await viewerContext.close();
    await setViewing({ plain_motion: 'faint', plain_motion_tiles: 'off' });
  });

  test('plain motion arriving while a list is scrolled counts, a Motion link holds until the setting is known, and Hidden lets a selection go while a direct link opens', async ({ context, page }) => {
    test.setTimeout(300_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await setViewing({ plain_motion: 'listed', plain_motion_tiles: 'off' });
    const pill = (p: Page) => p.locator('[data-new-events-pill]');
    const scrollBox = (p: Page) => p.locator('[data-events-scroll]:visible');
    const scrollTop = (list: Locator) => list.evaluate((el) => el.scrollTop);
    /** Scrolls a settled list past the 20 px threshold, capping its height if the fixture has too few rows to overflow. */
    const scrollDown = async (list: Locator) => {
      await list.evaluate((el) => {
        if (el.scrollHeight - el.clientHeight < 40) el.style.maxHeight = '100px';
        el.scrollTop = 40;
      });
      await expect.poll(() => scrollTop(list)).toBeGreaterThan(20);
    };

    // Item 1: the Events list on a phone and the camera's list, both scrolled down, while plain motion comes in.
    await page.setViewportSize({ width: 390, height: 420 });
    // WebKit says so when a camera view is left while its media sockets still connect (the steps
    // open one and move on), as the other camera specs allow.
    const policy = await watch(page, [/\/v0\/media\?.*WebSocket is closed before the connection is established\.$/]);
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(async () => {
      const r = await page.evaluate(() => (window as TestWindow).swEventsBrowser?.() ?? null);
      return r !== null && !r.loading && r.complete && r.rows > 1;
    }, { timeout: 20_000, message: 'the list settled' }).toBe(true);
    const cameraPage = await context.newPage();
    await cameraPage.setViewportSize({ width: 390, height: 660 });
    const cameraPolicy = await watch(cameraPage);
    await cameraPage.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
    const cameraRows = cameraPage.locator('[data-event-row]');
    await expect.poll(() => cameraRows.count(), { timeout: 20_000 }).toBeGreaterThan(1);
    // Away from live, so the Go live button counts arrivals too.
    await cameraRows.last().click();
    await expect(cameraPage.locator('[data-camera-screen]')).toHaveAttribute('data-timeline', 'recorded');
    await expect(cameraPage.locator('[data-camera-dock] [data-go-live]')).toHaveText('Go live');
    // The taller list can briefly overflow with paging skeletons, then fit every row and clamp scrollTop to zero.
    // Wait for paging to finish before sizing and scrolling the list.
    const cameraList = scrollBox(cameraPage);
    await expect(cameraList.locator('[data-events-end]')).toBeVisible({ timeout: 20_000 });
    await scrollDown(scrollBox(page));
    await scrollDown(cameraList);
    // A sway more than a minute after the newest incident's activity, so it is a row of its own.
    const all = [...await incidents('object'), ...await incidents('motion')];
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const at = Math.max(now + S, Math.max(...all.map((item) => item.activity_end_us)) + 65 * S);
    const before = (await incidents('motion')).length;
    await fixture.scriptAnalysis([box(at, 4, 0.05)]);
    const wait = 60_000 + Math.ceil((at - now) / 1_000);
    await expect.poll(async () => (await incidents('motion')).length, { timeout: wait, message: 'a new plain motion incident' }).toBeGreaterThan(before);
    await fixture.scriptAnalysis([]);
    await expect(pill(page)).toHaveText('1 new event ↑', { timeout: 15_000 });
    await expect(pill(cameraPage)).toHaveText('1 new event ↑', { timeout: 15_000 });
    await expect(pill(cameraPage)).toBeVisible();
    await expect(cameraPage.locator('[data-camera-dock] [data-go-live]')).toHaveText('Go live · 1');
    expect(await scrollTop(cameraList)).toBeGreaterThan(20);
    const [newMotion] = await incidents('motion');
    await expect(cameraRows.first()).not.toHaveAttribute('data-event-row', newMotion.id);
    await pill(cameraPage).click();
    await expect.poll(() => scrollTop(cameraList)).toBe(0);
    await expect(pill(cameraPage)).toHaveCount(0);
    await expect(cameraRows.first()).toHaveAttribute('data-event-row', newMotion.id);
    await cameraPolicy('the camera list while plain motion arrived');
    await cameraPage.close();

    // Item 3: a Motion link opened while the mirror's first snapshot (and with it Viewing) is held back keeps its
    // chip and its address, and lists motion once Listed is known.
    await page.setViewportSize({ width: 1440, height: 900 });
    let release!: () => void;
    const released = new Promise<void>((done) => { release = done; });
    await page.route('**/v0/snapshot*', async (route) => {
      await released;
      await route.continue();
    });
    await page.goto(`${fixture.origin}/events?classes=motion`);
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'true', { timeout: 15_000 });
    await page.waitForTimeout(1_000);
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=motion`);
    release();
    await expect.poll(async () => {
      const titles = await rowTitles(page);
      return titles.length > 0 && titles.every((title) => title === 'Motion');
    }, { timeout: 20_000 }).toBe(true);
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'true');
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=motion`);
    await page.unroute('**/v0/snapshot*');
    // Under Faint a Motion bookmark keeps its slug and its chip, and lists the plain motion it asks
    // for; Faint keeps motion out of the ordinary list only. With the chip off, the list is the ordinary one again.
    await setViewing({ plain_motion: 'faint' });
    await page.goto(`${fixture.origin}/events?classes=motion`);
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'true', { timeout: 15_000 });
    await expect.poll(async () => {
      const titles = await rowTitles(page);
      return titles.length > 0 && titles.every((title) => title === 'Motion');
    }, { timeout: 20_000 }).toBe(true);
    await page.waitForTimeout(1_000);
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=motion`);
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'true');
    await motionChip(page).click();
    await expect(page).toHaveURL(`${fixture.origin}/events`);
    await expect(motionChip(page)).toHaveCount(0);
    await expect.poll(async () => {
      const titles = await rowTitles(page);
      return titles.length > 0 && !titles.includes('Motion');
    }, { timeout: 20_000 }).toBe(true);
    await setViewing({ plain_motion: 'listed' });
    // A link naming Motion and a class keeps the class, since the chips take turns.
    await page.goto(`${fixture.origin}/events?classes=motion,person`);
    await expect(page).toHaveURL(`${fixture.origin}/events?classes=person`, { timeout: 15_000 });
    await expect(motionChip(page)).toHaveAttribute('aria-pressed', 'false');

    // Item 4: a motion row playing leaves the player when plain motion turns Hidden.
    await page.goto(`${fixture.origin}/events?classes=motion`);
    await expect(rows(page).first()).toBeVisible({ timeout: 20_000 });
    await rows(page).first().click();
    await expect(page.locator('[data-player-headline]')).toBeVisible({ timeout: 15_000 });
    await expect(page).toHaveURL(/[?&]ev=/);
    await expect(page.locator('[data-player-hidden-motion]')).toHaveCount(0);
    await setViewing({ plain_motion: 'hidden' });
    await expect(page.locator('[data-player-empty]')).toBeVisible({ timeout: 15_000 });
    await expect(page).toHaveURL(`${fixture.origin}/events`);
    // A direct link to a motion incident still opens it while Hidden, with a note saying why no list shows it.
    const note = 'Plain motion is hidden on this server, so this event isn’t listed.';
    await page.goto(`${fixture.origin}/events?ev=${motion.id}`);
    await expect(page.locator('[data-player-hidden-motion]')).toHaveText(note, { timeout: 15_000 });
    await expect(page.locator('[data-player-headline]')).toBeVisible();
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1&ev=${motion.id}`);
    await expect(page.locator('[data-hidden-motion-note]')).toHaveText(note, { timeout: 15_000 });
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-selected-event', motion.id);
    await setViewing({ plain_motion: 'faint' });
    await expect(page.locator('[data-hidden-motion-note]')).toHaveCount(0);
    // On the camera screen too, a change to Hidden lets the selected motion incident go, with its `ev`.
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-selected-event', motion.id);
    await setViewing({ plain_motion: 'hidden' });
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-selected-event', '', { timeout: 15_000 });
    await expect(page).not.toHaveURL(/[?&]ev=/);
    await expect(page.locator('[data-hidden-motion-note]')).toHaveCount(0);
    // On a phone a direct link to it while Hidden opens it in the camera view, where the player is, with the note.
    await page.setViewportSize({ width: 390, height: 660 });
    // Each move from the camera view to Events tears its media sockets down, maybe still connecting.
    await policy.teardown(() => page.goto(`${fixture.origin}/events?ev=${motion.id}`));
    await expect(page).toHaveURL(new RegExp(`/camera/${camera}\\?.*ev=${motion.id}`), { timeout: 15_000 });
    await expect(page.locator('[data-hidden-motion-note]')).toHaveText(note, { timeout: 15_000 });
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-selected-event', motion.id);
    // A Disabled camera's link: the note above the snapshot, and no footage, on Events and on the camera's page.
    await page.setViewportSize({ width: 1440, height: 900 });
    await fixture.setCameraState(camera, 'disabled');
    try {
      await policy.teardown(() => page.goto(`${fixture.origin}/events?ev=${motion.id}`));
      const disabled = page.locator('[data-player-disabled]');
      await expect(disabled.locator('[data-player-hidden-motion]')).toHaveText(note, { timeout: 15_000 });
      await expect(page.locator('[data-events-player] video')).toHaveCount(0);
      const above = async (upper: string, lower: string) => {
        const a = await page.locator(upper).first().boundingBox();
        const b = await page.locator(lower).first().boundingBox();
        return a !== null && b !== null && a.y + a.height <= b.y + 1;
      };
      await expect.poll(() => above('[data-player-disabled] [data-player-hidden-motion]', '[data-player-disabled] [data-disabled-event]')).toBe(true);
      await page.goto(`${fixture.origin}/camera/${camera}?ev=${motion.id}`);
      await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-state', 'disabled', { timeout: 15_000 });
      await expect(page.locator('[data-hidden-motion-note]')).toHaveText(note, { timeout: 15_000 });
      await expect(page.locator('video')).toHaveCount(0);
      await expect.poll(() => above('[data-hidden-motion-note]', '[data-disabled-event]')).toBe(true);
    } finally {
      await fixture.setCameraState(camera, 'active');
    }
    await setViewing({ plain_motion: 'faint' });
    await policy('links, selections and arrivals');
  });

  test('the events states: loading a day on a slow link, nothing matches, and detection down', async ({ context, page }) => {
    test.setTimeout(240_000);
    await open(context, page);
    const policy = await watch(page);
    const objects = (await incidents('object')).length;

    // Loading a day on a slow link: skeleton rows and a sheen on the strip while the requests are out, then a line.
    let hold = true;
    const held: (() => void)[] = [];
    await page.route(/\/v0\/(incidents|activity\/days)\?/, async (route) => {
      if (!hold) return route.continue();
      await new Promise<void>((done) => held.push(done));
      await route.continue();
    });
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-skeleton]').first()).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-day-strip] .days [data-day]').last()).toHaveClass(/loading/);
    await expect(page.locator('[data-events-slow]')).toHaveCount(0);
    await expect(page.locator('[data-events-slow]')).toHaveText('Still loading. The link to the server is slow.', { timeout: 6_000 });
    hold = false;
    for (const done of held.splice(0)) done();
    await listSettled(page, objects);
    await expect(page.locator('[data-events-slow]')).toHaveCount(0);
    await expect(page.locator('[data-events-skeleton]')).toHaveCount(0);
    await page.unroute(/\/v0\/(incidents|activity\/days)\?/);

    // Nothing matches: the words, Clear filters and Search all 30 days.
    await page.locator('[data-filter-bar] [data-class-chip="vehicle"]').click();
    const none = page.locator('[data-events-empty="no-matches"]');
    await expect(none).toContainText('Nothing matches');
    await expect(none).toContainText('No vehicles today.');
    await none.locator('[data-search-all]').click();
    await expect(page).toHaveURL(`${fixture.origin}/events?days=all&classes=vehicle`);
    await expect(none).toContainText('No vehicles in the last 30 days.');
    await none.locator('[data-empty-clear]').click();
    await expect(page).toHaveURL(`${fixture.origin}/events?days=all`);
    await listSettled(page, objects);
    await expect(page.locator('[data-events-banner]')).toHaveCount(0);

    // Detection down: the detector fails to load at a model change, and the banner says so over the list.
    const analysis = async (model: string) => {
      const current = await fixture.api<{ value: Record<string, unknown> & { detector: Record<string, unknown> } }>('GET', '/analysis');
      const { models: _models, ...settings } = current.value.value;
      await fixture.api('PUT', '/analysis', { ...settings, detector: { ...settings.detector, model } }, { 'If-Match': current.etag ?? '' });
    };
    await fixture.failDetectorLoad(true);
    await analysis('fake@2');
    const banner = page.locator('[data-events-banner]');
    await expect(banner).toContainText('Detection is paused on this server', { timeout: 60_000 });
    await expect(banner).toContainText('Recorded footage still plays.');
    // Health never says motion is still watched, so the banner promises nothing about movement.
    await expect(banner).not.toContainText('Movement');
    await listSettled(page, objects);
    await fixture.failDetectorLoad(false);
    await analysis('fake@1');
    await expect(banner).toHaveCount(0, { timeout: 60_000 });
    await policy('events states');
  });
});

// The camera screen's [ steps over plain motion as the server's Viewing says, on the
// standalone camera screen, which takes the setting from the frame. Its own fixture, so the incidents it makes are the
// camera's only ones and the tests above keep theirs.
test.describe('[ on the camera screen follows plain motion', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camera: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camera = fixture.cameras[0].id;
    // Short pre-roll and post-roll, as above, so each incident ends a few seconds after its last sighting.
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${camera}`);
    const main = [
      ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
      { key: 'pre_roll_us', value: 2 * S },
      { key: 'post_roll_us', value: 3 * S },
    ];
    await fixture.api('PUT', `/cameras/${camera}`, { ...current.value.value, settings: { main, sub: current.value.value.settings.sub } },
      { 'If-Match': current.etag ?? '' });
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function setViewing(change: Partial<Viewing>) {
    const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...current.value.value, ...change }, { 'If-Match': current.etag ?? '' });
  }
  const closed = async (kind: 'object' | 'motion') =>
    (await fixture.api<IncidentPage>('GET', `/incidents?kinds=${kind}&order=asc&limit=50`)).value.items.filter((item) => item.end_us != null);

  test('with plain motion listed, [ from the later object stops on the motion between it and the earlier object; with faint and hidden it goes straight to the earlier object', async ({ context, page }) => {
    test.setTimeout(420_000);
    // A person, plain motion 70 s later, and a person 70 s after that: three incidents, apart by more than a minute.
    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 3 * S;
    await fixture.scriptAnalysis([box(base, 3, 0.9), box(base + 70 * S, 4, 0.05), box(base + 140 * S, 3, 0.9)]);
    await expect.poll(async () => (await closed('object')).length, { timeout: 300_000, message: 'two closed person incidents' }).toBeGreaterThanOrEqual(2);
    await expect.poll(async () => (await closed('motion')).length, { timeout: 30_000, message: 'a closed plain motion incident' }).toBeGreaterThanOrEqual(1);
    await fixture.scriptAnalysis([]);
    const [earlier, later] = await closed('object');
    const [motion] = await closed('motion');
    expect(motion.classes).toEqual([]);
    expect(earlier.start_us).toBeLessThan(motion.start_us);
    expect(motion.start_us).toBeLessThan(later.start_us);

    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    const screen = page.locator('[data-camera-screen]');
    const selected = () => screen.getAttribute('data-selected-event');
    for (const [setting, before] of [['listed', motion], ['faint', earlier], ['hidden', earlier]] as const) {
      await setViewing({ plain_motion: setting });
      await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
      // The screen follows the setting (the frame hands the server's Viewing to the standalone camera screen).
      await expect.poll(() => page.evaluate(() => {
        const t = (window as TestWindow).swCameraTimeline?.();
        return t && t.daysLoaded >= 1 ? t.events.plainMotion : null;
      }), { timeout: 30_000, message: `the camera screen follows ${setting}` }).toBe(setting);
      await expect(screen).toHaveAttribute('data-timeline', 'live');
      await page.locator('main[data-screen]').focus();
      // From live, [ opens the later person; [ again at once (within 3 s of its start) the event before it.
      await page.keyboard.press('[');
      await expect.poll(selected, { message: `${setting}: the later person` }).toBe(later.id);
      await page.keyboard.press('[');
      await expect.poll(selected, { message: `${setting}: the event before it` }).toBe(before.id);
    }
    await setViewing({ plain_motion: 'faint' });
    await policy('[ over plain motion');
  });
});
