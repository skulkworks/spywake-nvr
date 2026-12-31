import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The camera switcher on the camera screen ("Switching camera"), in Chrome and WebKit, against
// the fixture server. Every context goes through useLoopbackApp before its first page, and every browser is the
// project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or attaches a
// picture of a camera: every assertion is on the address, attributes, element geometry and text, and on the screen's
// own readouts (`data-picture-us`, `swCameraZoom`).
//
// The fixture has three recording cameras, one recording only its sub stream, eight more on an endpoint that never
// answers, so they stay connecting with nothing recorded (the list is long enough for its filter and, in a short
// window, to scroll), and a fourth recording camera that is removed, which is never listed. (A Disabled camera is not
// listed either, and a Hidden one is listed under its own heading: camera-states.spec.ts covers both.)
// Touch swipes are real touch input in Chrome (the DevTools protocol's Input.dispatchTouchEvent); WebKit has no raw
// touch input in Playwright, so the swipes run in Chrome only.

const S = 1_000_000;
const OFF = ['Back gate', 'Front gate', 'Garage', 'Shed', 'Café terrace', 'Loft', 'Pond', 'Workshop'];
/** The cameras listed: three recording, one recording its sub stream alone, and those still connecting. */
const LISTED = 3 + 1 + OFF.length;

type Timeline = { view: { playheadUs: number; spanUs: number; widthPx: number }; serverNowUs: number; daysLoaded: number; runsInView: number; inFlight: number; status: string };
type TestWindow = Window & {
  swCameraTimeline?: () => Timeline;
  swCameraZoom?: () => { level: number; zoomed: boolean };
};

const screen = (page: Page) => page.locator('[data-camera-screen]');
const nameButton = (page: Page) => page.locator('[data-switcher-button]');
const layer = (page: Page) => page.locator('[data-switcher-layer]');
const rows = (page: Page) => page.locator('[data-switcher-row]');
const timeline = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;
const zoomOf = (page: Page) => page.evaluate(() => (window as TestWindow).swCameraZoom!());
const rowIds = (page: Page) => rows(page).evaluateAll((items) => items.map((item) => item.getAttribute('data-switcher-row')));
const picture = (page: Page) => page.evaluate(() => {
  const root = document.querySelector('[data-camera-screen]')!;
  return { kind: root.getAttribute('data-playback') ?? '', pictureUs: Number(root.getAttribute('data-picture-us') || NaN) };
});

/**
 * Page errors and console errors. WebKit logs a media socket the screen closes before it has opened (leaving a camera
 * while it connects) as an error; in WebKit, and for the fixture's media socket only, that one is let through.
 */
function errorsOf(page: Page, browserName: string, origin: string) {
  const errors: string[] = [];
  const media = `${origin.replace(/^https:/, 'wss:')}/v0/media?`;
  const closedEarly = (text: string) => browserName === 'webkit' && text.includes(media)
    && text.endsWith('WebSocket is closed before the connection is established.');
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    if (message.type() === 'error' && !closedEarly(message.text())) errors.push(`console: ${message.text()}`);
  });
  return errors;
}

/** A link in the page, followed in place by the app (no reload). */
const followLink = (page: Page, href: string) => page.evaluate((to) => {
  const a = document.createElement('a');
  a.href = to;
  a.textContent = 'at a time';
  document.body.append(a);
  a.click();
  a.remove();
}, href);

/** The streams of the camera's open recorded lanes. */
const archiveStreams = (page: Page, camera: string) => page.evaluate((id) => ((window as Window & { swMediaCensus?: () => { lanes: { camera: string; purpose: string; stream: string; kind: string }[] } | null }).swMediaCensus?.()?.lanes ?? [])
  .filter((lane) => lane.camera === id && lane.kind === 'recorded' && lane.purpose === 'archive').map((lane) => lane.stream), camera);

/** The grid's cameras in the order of their number keys (1–9, then 0), then those past the tenth as the grid drew them. */
async function gridOrder(page: Page) {
  await expect(page.locator('a.tile')).toHaveCount(LISTED);
  const tiles = await page.locator('a.tile').evaluateAll((items) => items.map((item) => [item.getAttribute('data-camera'), item.getAttribute('aria-keyshortcuts')] as const));
  const rank = (key: string | null) => (key === null ? Infinity : key === '0' ? 10 : Number(key));
  return [...tiles].sort((a, b) => rank(a[1]) - rank(b[1])).map(([id]) => id!);
}

/** A drag on the track that lets the playhead go at `targetUs`. */
async function dragTo(page: Page, targetUs: number) {
  const t = await timeline(page);
  const dx = ((t.view.playheadUs - targetUs) * t.view.widthPx) / t.view.spanUs;
  const box = (await page.locator('[data-camera-dock] .sw-gestures').boundingBox())!;
  const x = box.x + box.width * (dx > 0 ? 0.15 : 0.85);
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  for (let i = 1; i <= 12; i++) await page.mouse.move(x + (dx * i) / 12, y);
  await page.waitForTimeout(150);
  await page.mouse.up();
}

/** The coverage of the camera on screen is in, with the dock at 5 min. */
async function covered(page: Page) {
  await expect.poll(async () => {
    const t = await timeline(page);
    return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
  }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
  await page.locator('[data-zoom-slider]').focus();
  await page.keyboard.press('End');
  await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60 * S));
  await page.locator('main[data-screen]').focus();
}

/** One finger in Chrome, through the DevTools protocol: down at `from`, across in steps, up at `to`. */
async function fingerSwipe(page: Page, from: { x: number; y: number }, to: { x: number; y: number }) {
  const cdp = await page.context().newCDPSession(page);
  const send = (type: string, points: { x: number; y: number }[]) => cdp.send('Input.dispatchTouchEvent', {
    type, touchPoints: points.map(({ x, y }) => ({ id: 1, x, y, radiusX: 1, radiusY: 1, force: 1 })),
  } as never);
  await send('touchStart', [from]);
  for (let i = 1; i <= 6; i++) await send('touchMove', [{ x: from.x + ((to.x - from.x) * i) / 6, y: from.y + ((to.y - from.y) * i) / 6 }]);
  await send('touchEnd', []);
  await cdp.detach();
}

/**
 * Two fingers in Chrome, through the DevTools protocol: the first goes down at `first`, then the second at `second`;
 * the finger named by `moves` goes across to `to` in steps; then the second lifts, then the first.
 */
async function twoFingers(page: Page, first: { x: number; y: number }, second: { x: number; y: number }, to: { x: number; y: number }, moves: 'first' | 'second') {
  const cdp = await page.context().newCDPSession(page);
  const send = (type: string, points: { id: number; x: number; y: number }[]) => cdp.send('Input.dispatchTouchEvent', {
    type, touchPoints: points.map(({ id, x, y }) => ({ id, x, y, radiusX: 1, radiusY: 1, force: 1 })),
  } as never);
  let a = { id: 1, ...first }, b = { id: 2, ...second };
  await send('touchStart', [a]);
  await send('touchStart', [a, b]);
  const from = moves === 'first' ? first : second;
  for (let i = 1; i <= 6; i++) {
    const at = { x: from.x + ((to.x - from.x) * i) / 6, y: from.y + ((to.y - from.y) * i) / 6 };
    if (moves === 'first') a = { id: 1, ...at };
    else b = { id: 2, ...at };
    await send('touchMove', [a, b]);
  }
  await send('touchEnd', [a]);
  await send('touchEnd', []);
  await cdp.detach();
}

test.describe('the camera switcher', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let ids: string[];
  let removed: string;
  let subOnly: string;
  const off: Record<string, string> = {};

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4);
    admin = await fixture.sessionCookie();
    const silent = await fixture.silentEndpoint();
    for (const name of OFF) {
      off[name] = (await fixture.addCamera(name, silent, 'off')).id;
    }
    // Camera 1's picture again, its main stream not recorded and its sub stream recorded.
    subOnly = (await fixture.addCamera('Yard (sub only)', fixture.cameras[0].config.endpoints as { main: string; sub: string }, 'off', 'continuous')).id;
    // Footage to switch through, and a recorded camera removed: never listed.
    await new Promise((resolve) => setTimeout(resolve, 25_000));
    removed = (await fixture.removeCamera(3)).id;
    ids = fixture.cameras.slice(0, 3).map((camera) => camera.id);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  test('the name opens the cameras in the grid’s order with their state; picking one opens it live in place, the address and the camera following', async ({ context, page, browserName }) => {
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(fixture.origin + '/');
    const order = await gridOrder(page);
    await page.locator(`a.tile[data-camera="${ids[0]}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);

    await expect(nameButton(page)).toHaveText('Camera 1');
    await expect(nameButton(page)).toHaveAttribute('aria-expanded', 'false');
    await nameButton(page).click();
    await expect(layer(page)).toHaveAttribute('data-switcher-layer', 'popover');
    await expect(nameButton(page)).toHaveAttribute('aria-expanded', 'true');
    // Every camera of the grid in its order; the removed one is not there.
    expect(await rowIds(page)).toEqual(order);
    expect(order).not.toContain(removed);
    // The one on screen is marked and highlighted; each says its state as its tile does.
    await expect(page.locator(`[data-switcher-row="${ids[0]}"]`)).toHaveAttribute('aria-current', 'true');
    await expect(page.locator(`[data-switcher-row="${ids[0]}"]`)).toHaveAttribute('aria-selected', 'true');
    for (const id of ids) await expect(page.locator(`[data-switcher-row="${id}"] .state`)).toHaveText('Live');
    // A source that never answers: connecting, until the server gives up on it for a while.
    for (const name of OFF) await expect(page.locator(`[data-switcher-row="${off[name]}"] .state`)).toHaveText(/^(Connecting|Stalled \S+|Offline)$/);
    // The list sits under the name, inside the window.
    const button = (await nameButton(page).boundingBox())!;
    const panel = (await page.locator('[data-switcher]').boundingBox())!;
    expect(panel.y).toBeGreaterThanOrEqual(button.y + button.height);
    expect(panel.y + panel.height).toBeLessThanOrEqual(900);

    await page.locator(`[data-switcher-row="${ids[1]}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await expect(screen(page)).toHaveAttribute('data-camera', ids[1]);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
    await expect(layer(page)).toHaveCount(0);
    await expect(page).toHaveTitle('Camera 2 · Spywake');
    // In place of the camera before: one step back reaches the grid.
    await page.goBack();
    await expect(page).toHaveURL(fixture.origin + '/');
    expect(errors).toEqual([]);
  });

  test('typing filters a long list, the arrows and Enter pick, Esc closes and gives focus back to the name, and a click outside only closes', async ({ context, page, browserName }) => {
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await expect(nameButton(page)).toBeVisible();

    // C opens it, focus in the filter field.
    await page.keyboard.press('c');
    await expect(layer(page)).toBeVisible();
    await expect(page.locator('[data-switcher-filter]')).toBeFocused();
    const all = await rowIds(page);
    expect(all).toHaveLength(LISTED);
    await page.keyboard.type('gate');
    expect(await rowIds(page)).toEqual(all.filter((id) => id === off['Back gate'] || id === off['Front gate']));
    await expect(rows(page).first()).toHaveAttribute('aria-selected', 'true');
    // Any case, without accents.
    await page.locator('[data-switcher-filter]').fill('CAFE');
    expect(await rowIds(page)).toEqual([off['Café terrace']]);
    await page.locator('[data-switcher-filter]').fill('zebra');
    await expect(rows(page)).toHaveCount(0);
    await expect(page.locator('[data-switcher] .none')).toHaveText('No camera matches “zebra”');

    // Esc closes it, focus back on the name; the screen is where it was.
    await page.keyboard.press('Escape');
    await expect(layer(page)).toHaveCount(0);
    await expect(nameButton(page)).toBeFocused();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    await expect(screen(page)).toHaveAttribute('data-overlay', 'shown');

    // A click outside closes it and does nothing else: the panel stays down.
    await nameButton(page).click();
    await expect(layer(page)).toBeVisible();
    await page.mouse.click(720, 600);
    await expect(layer(page)).toHaveCount(0);
    await page.waitForTimeout(500);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');

    // The arrows from the camera on screen, then Enter.
    await page.keyboard.press('c');
    const order = await rowIds(page);
    const at = order.indexOf(ids[0]);
    await page.keyboard.press('ArrowDown');
    await expect(rows(page).nth(at + 1)).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${order[at + 1]}`);
    await expect(screen(page)).toHaveAttribute('data-camera', order[at + 1]!);
    expect(errors).toEqual([]);
  });

  test('a list that scrolls stays where the person scrolled it while the states tick; the keys still bring the highlight into view', async ({ context, page, browserName }) => {
    await open(context, page, { width: 1440, height: 420 });
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await nameButton(page).click();
    await expect(rows(page)).toHaveCount(LISTED);
    const list = page.locator('[data-switcher] [role="listbox"]');
    const scroll = () => list.evaluate((element) => ({ top: element.scrollTop, room: element.scrollHeight - element.clientHeight }));
    expect((await scroll()).room).toBeGreaterThan(40);
    expect((await scroll()).top).toBe(0);
    // Scrolled to the bottom by hand; two ticks of the states later it is still there.
    await list.evaluate((element) => { element.scrollTop = element.scrollHeight; });
    const bottom = (await scroll()).top;
    expect(bottom).toBeGreaterThan(40);
    await page.waitForTimeout(2_300);
    expect((await scroll()).top).toBe(bottom);
    // The keys bring the highlight back into view (focus is in the filter, where Home and End move the caret).
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    // The first row in view: the list's own 4 px padding may stay above it.
    await expect.poll(async () => (await scroll()).top).toBeLessThanOrEqual(4);
    expect(errors).toEqual([]);
  });

  test('a phone shows the list as a sheet from the bottom', async ({ context, page, browserName }) => {
    await open(context, page, { width: 390, height: 844 });
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await nameButton(page).click();
    await expect(layer(page)).toHaveAttribute('data-switcher-layer', 'sheet');
    const sheet = (await page.locator('[data-switcher]').boundingBox())!;
    expect(Math.round(sheet.x)).toBe(0);
    expect(Math.round(sheet.width)).toBe(390);
    expect(Math.round(sheet.y + sheet.height)).toBe(844);
    expect(sheet.height).toBeLessThanOrEqual(844 * 0.7 + 1);
    await expect(page.locator('[data-switcher] h2')).toHaveText('Choose camera');
    // Every row is at least 32 px tall (44 px on a coarse pointer).
    const heights = await rows(page).evaluateAll((items) => items.map((item) => item.getBoundingClientRect().height));
    expect(Math.min(...heights)).toBeGreaterThanOrEqual(32);
    // Done closes it, by a tap or by Enter on it, even with a row highlighted; a row opens its camera.
    await page.locator('[data-switcher] .done').click();
    await expect(layer(page)).toHaveCount(0);
    await nameButton(page).click();
    await page.locator('[data-switcher-filter]').fill('gate');
    await expect(rows(page).first()).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Tab');
    await expect(page.locator('[data-switcher] .done')).toBeFocused();
    await page.keyboard.press('Enter');
    await expect(layer(page)).toHaveCount(0);
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await expect(nameButton(page)).toBeFocused();
    await nameButton(page).click();
    await page.locator(`[data-switcher-row="${ids[2]}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[2]}?panel=1`);
    await expect(screen(page)).toHaveAttribute('data-camera', ids[2]);
    expect(errors).toEqual([]);
  });

  test('a sheet that turns into a popover keeps focus in the switcher, and the camera\'s keys do nothing while it is open, wherever the focus is', async ({ context, page, browserName }) => {
    await open(context, page, { width: 390, height: 844 });
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await expect(nameButton(page)).toBeVisible();
    await nameButton(page).click();
    await expect(layer(page)).toHaveAttribute('data-switcher-layer', 'sheet');
    const done = page.locator('[data-switcher] .done');
    await done.focus();
    await expect(done).toBeFocused();
    const inSwitcher = () => page.evaluate(() => document.activeElement?.closest('[data-switcher]') != null);

    // Wider: the sheet is a popover, Done goes, and focus stays in the switcher.
    await page.setViewportSize({ width: 1440, height: 900 });
    await expect(layer(page)).toHaveAttribute('data-switcher-layer', 'popover');
    await expect(done).toHaveCount(0);
    await expect.poll(inSwitcher).toBe(true);
    for (const key of ['1', '2', 't']) await page.keyboard.press(key);
    // With focus nowhere in particular, the camera's keys still do nothing while the list is open.
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    for (const key of ['1', '2', 't']) await page.keyboard.press(key);
    await page.waitForTimeout(500);
    await expect(screen(page)).toHaveAttribute('data-camera', ids[0]);
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await expect(layer(page)).toHaveCount(1);
    expect(errors).toEqual([]);
  });

  test('away from live a switch keeps the time, paused or playing, where the other camera has footage, and goes live where it has none; the panel stays up', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await covered(page);
    await dragTo(page, (await timeline(page)).serverNowUs - 12 * S);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const before = await picture(page);

    // Paused at a time camera 2 has footage: camera 2 at that time, paused.
    await page.keyboard.press('c');
    await page.locator(`[data-switcher-row="${ids[1]}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-camera', ids[1]);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const after = await picture(page);
    expect(Math.abs(after.pictureUs - before.pictureUs)).toBeLessThan(2 * S);
    // The time stays in the address while the picture is still there; the panel is still up.
    await expect(page).toHaveURL(new RegExp(`/camera/${ids[1]}\\?t=\\d+&panel=1$`));
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');

    // Playing: camera 3 at that time, playing. Playing drops the time from the address.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', /^(playing|following)$/, { timeout: 15_000 });
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}?panel=1`);
    await page.keyboard.press('c');
    await page.locator(`[data-switcher-row="${ids[2]}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-camera', ids[2]);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', /^(playing|following)$/, { timeout: 15_000 });
    const playing = await picture(page);
    expect(Math.abs(playing.pictureUs - after.pictureUs)).toBeLessThan(10 * S);
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[2]}?panel=1`);

    // A camera with nothing recorded: live.
    await page.keyboard.press('c');
    await page.locator(`[data-switcher-row="${off.Garage}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-camera', off.Garage);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${off.Garage}?panel=1`);
    expect(errors).toEqual([]);
  });

  test('away from live a switch to a camera whose footage then is its sub stream alone opens there on the sub stream', async ({ context, page, browserName }) => {
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await covered(page);
    await dragTo(page, (await timeline(page)).serverNowUs - 12 * S);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const before = await picture(page);

    await page.keyboard.press('c');
    await page.locator(`[data-switcher-row="${subOnly}"]`).click();
    await expect(screen(page)).toHaveAttribute('data-camera', subOnly);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const after = await picture(page);
    expect(Math.abs(after.pictureUs - before.pictureUs)).toBeLessThan(2 * S);
    // The recorded lane is the sub stream's.
    expect(await archiveStreams(page, subOnly)).toContain('sub');
    expect(errors).toEqual([]);
  });

  test('the stream chip names the picture on screen: the live stream live, the recording\'s stream and size away from live (SD on sub-only footage)', async ({ context, page, browserName }) => {
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    const chip = page.locator('[data-stream-chip]');
    await page.goto(`${fixture.origin}/camera/${subOnly}?panel=1`);
    await covered(page);
    await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
    await expect(chip).toHaveText(/^(4K|HD)$/, { timeout: 15_000 });
    const live = (await chip.textContent())!;

    // Paused on its footage, which is its sub stream's alone: SD.
    await dragTo(page, (await timeline(page)).serverNowUs - 12 * S);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    // (The scrub card's lane is the sub stream's too.)
    const streams = await archiveStreams(page, subOnly);
    expect(streams).toContain('sub');
    expect(streams).not.toContain('main');
    await expect(chip).toHaveText('SD');

    // Live again: the live stream's.
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(chip).toHaveText(live, { timeout: 15_000 });
    expect(errors).toEqual([]);
  });

  test('the zoom resets on a switch, by the list and by a number key', async ({ context, page, browserName }) => {
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(fixture.origin + '/');
    const order = await gridOrder(page);
    await page.locator(`a.tile[data-camera="${ids[0]}"]`).click();
    const apple = await page.evaluate(() => /mac|iphone|ipad/i.test(navigator.platform));
    const zoomIn = async () => {
      await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
      await page.keyboard.press(`${apple ? 'Meta' : 'Control'}+ArrowUp`);
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
    };
    const unzoomed = async (camera: string) => {
      await expect(screen(page)).toHaveAttribute('data-camera', camera);
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
      expect((await zoomOf(page)).level).toBe(1);
    };

    // By the list's keys: the next camera from the one on screen.
    await zoomIn();
    await page.keyboard.press('c');
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await unzoomed(order[order.indexOf(ids[0]) + 1]);

    // By a click in the list.
    await page.keyboard.press('c');
    await page.locator(`[data-switcher-row="${ids[1]}"]`).click();
    await unzoomed(ids[1]);

    // By a number key.
    await zoomIn();
    await page.keyboard.press(String((order.indexOf(ids[2]) + 1) % 10));
    await unzoomed(ids[2]);
    expect(errors).toEqual([]);
  });

  test('a sideways swipe on the picture goes to the next or previous camera in the grid’s order, round the ends, and not on a zoomed picture', async ({ browser, browserName }) => {
    test.skip(browserName !== 'chromium', 'WebKit has no raw touch input in Playwright');
    test.setTimeout(200_000);
    const context = await browser.newContext({ hasTouch: true, viewport: { width: 390, height: 844 } });
    const page = await context.newPage();
    try {
      await open(context, page, { width: 390, height: 844 });
      const errors = errorsOf(page, browserName, fixture.origin);
      await page.goto(fixture.origin + '/');
      const order = await gridOrder(page);
      const n = order.length;
      const at = order.indexOf(ids[0]);
      await page.locator(`a.tile[data-camera="${ids[0]}"]`).click();
      await expect(screen(page)).toHaveAttribute('data-camera', ids[0]);
      const stage = (await page.locator('.stage').boundingBox())!;
      const mid = { x: stage.x + stage.width / 2, y: stage.y + stage.height / 2 };
      const left = () => fingerSwipe(page, { x: mid.x + 100, y: mid.y }, { x: mid.x - 100, y: mid.y + 10 });
      const right = () => fingerSwipe(page, { x: mid.x - 100, y: mid.y }, { x: mid.x + 100, y: mid.y });

      // To the left: the next camera, in place of this one. To the right: the previous one.
      await left();
      await expect(screen(page)).toHaveAttribute('data-camera', order[(at + 1) % n]);
      await expect(page).toHaveURL(`${fixture.origin}/camera/${order[(at + 1) % n]}?panel=1`);
      await right();
      await expect(screen(page)).toHaveAttribute('data-camera', ids[0]);
      await right();
      await expect(screen(page)).toHaveAttribute('data-camera', order[(at - 1 + n) % n]);
      // Two fingers are never a swipe: one held on Back while another swipes the picture, or one swiping the picture
      // while another touches Back.
      // The overlay up, so a finger can be on Back.
      await page.mouse.move(10, 10);
      await page.mouse.move(20, 20);
      await expect(screen(page)).toHaveAttribute('data-overlay', 'shown');
      const back = (await page.locator('.overlay .back').boundingBox())!;
      const onBack = { x: back.x + back.width / 2, y: back.y + back.height / 2 };
      const before = await screen(page).getAttribute('data-camera');
      await twoFingers(page, onBack, { x: mid.x + 100, y: mid.y }, { x: mid.x - 100, y: mid.y }, 'second');
      await page.waitForTimeout(500);
      await expect(screen(page)).toHaveAttribute('data-camera', before!);
      await twoFingers(page, { x: mid.x + 100, y: mid.y }, onBack, { x: mid.x - 100, y: mid.y }, 'first');
      await page.waitForTimeout(500);
      await expect(screen(page)).toHaveAttribute('data-camera', before!);
      await expect(page).toHaveURL(`${fixture.origin}/camera/${before}?panel=1`);

      // Round the ends: from the last camera to the first, and back.
      for (let i = (at - 1 + n) % n; i < n - 1; i++) await left();
      await expect(screen(page)).toHaveAttribute('data-camera', order[n - 1]);
      await left();
      await expect(screen(page)).toHaveAttribute('data-camera', order[0]);
      await right();
      await expect(screen(page)).toHaveAttribute('data-camera', order[n - 1]);
      // Too steep is no swipe.
      await fingerSwipe(page, { x: mid.x + 60, y: mid.y - 80 }, { x: mid.x - 60, y: mid.y + 80 });
      await page.waitForTimeout(500);
      await expect(screen(page)).toHaveAttribute('data-camera', order[n - 1]);
      // One step back reaches the grid: every swipe replaced the camera before it.
      await page.goBack();
      await expect(page).toHaveURL(fixture.origin + '/');

      // On a zoomed picture one finger moves the picture instead.
      await page.locator(`a.tile[data-camera="${ids[0]}"]`).click();
      await expect(screen(page)).toHaveAttribute('data-live', 'true', { timeout: 30_000 });
      // A double tap no longer zooms, so zoom with the keys.
      const apple = await page.evaluate(() => /mac|iphone|ipad/i.test(navigator.platform));
      await page.keyboard.press(`${apple ? 'Meta' : 'Control'}+ArrowUp`);
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
      await left();
      await page.waitForTimeout(500);
      await expect(screen(page)).toHaveAttribute('data-camera', ids[0]);
      await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
      expect(errors).toEqual([]);
    } finally {
      await context.close();
    }
  });

  test('a time link keeps its time in the address while the picture is still there, so a reload reopens there paused; playing, seeking, stepping or going live drops it', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await covered(page);
    const at = Math.round((await timeline(page)).serverNowUs - 12 * S);
    const link = `${fixture.origin}/camera/${ids[0]}?t=${at}&panel=1`;
    const bare = `${fixture.origin}/camera/${ids[0]}?panel=1`;
    const opened = async () => {
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      expect(Math.abs((await picture(page)).pictureUs - at)).toBeLessThan(2 * S);
    };

    // Untouched, across the status ticks: the time stays, and a reload reopens there, paused.
    await page.goto(link);
    await opened();
    await page.waitForTimeout(2_500);
    await expect(page).toHaveURL(link);
    await page.reload();
    await opened();
    await expect(page).toHaveURL(link);

    // A step drops it.
    await page.keyboard.press('.');
    await expect(page).toHaveURL(bare);
    // So does playing.
    await page.goto(link);
    await opened();
    await page.keyboard.press(' ');
    await expect(page).toHaveURL(bare);
    // A seek elsewhere.
    await page.goto(link);
    await opened();
    await dragTo(page, at - 5 * S);
    await expect(page).toHaveURL(bare);
    // And going live.
    await page.goto(link);
    await opened();
    await page.locator('[data-camera-dock] [data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await expect(page).toHaveURL(bare);
    expect(errors).toEqual([]);
  });

  test('a new time for the camera already open moves its picture there, in place, and Back and Forward do the same; Back to no time goes live', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    const bare = `${fixture.origin}/camera/${ids[0]}?panel=1`;
    await page.goto(bare);
    await covered(page);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    const now = (await timeline(page)).serverNowUs;
    const first = Math.round(now - 12 * S), second = Math.round(now - 20 * S);
    const linkTo = (t: number) => `${fixture.origin}/camera/${ids[0]}?t=${t}&panel=1`;
    // A link in the page, followed in place (no reload: the marker stays).
    const follow = (href: string) => followLink(page, href);
    const at = async (t: number) => {
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      await expect.poll(async () => Math.abs((await picture(page)).pictureUs - t) < 2 * S, { timeout: 15_000 }).toBe(true);
    };
    await page.evaluate(() => { (window as Window & { swSameDocument?: boolean }).swSameDocument = true; });
    const sameDocument = () => page.evaluate(() => (window as Window & { swSameDocument?: boolean }).swSameDocument === true);

    await follow(linkTo(first));
    await expect(page).toHaveURL(linkTo(first));
    await at(first);
    await follow(linkTo(second));
    await expect(page).toHaveURL(linkTo(second));
    await at(second);
    expect(await sameDocument()).toBe(true);

    await page.goBack();
    await expect(page).toHaveURL(linkTo(first));
    await at(first);
    await page.goBack();
    await expect(page).toHaveURL(bare);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await page.goForward();
    await expect(page).toHaveURL(linkTo(first));
    await at(first);
    await page.goForward();
    await expect(page).toHaveURL(linkTo(second));
    await at(second);
    expect(await sameDocument()).toBe(true);
    expect(errors).toEqual([]);
  });

  test('a seek to a time on the other stream replaces the recorded lane: a link from sub-only footage to main-only footage shows main at the time', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const index = fixture.cameras.findIndex((camera) => camera.id === subOnly);
    const modes = async (main: 'continuous' | 'off', sub: 'continuous' | 'off') => {
      const settings = fixture.cameras[index].config.settings as Record<'main' | 'sub', { key: string; value: unknown }[]>;
      for (const [stream, value] of [['main', main], ['sub', sub]] as const) {
        settings[stream] = settings[stream].map((entry) => (entry.key === 'mode' ? { ...entry, value } : entry));
      }
      await fixture.updateCamera(index, {});
    };
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    // Sub alone until now, then main alone.
    await page.goto(`${fixture.origin}/camera/${subOnly}?panel=1`);
    await covered(page);
    const subAt = Math.round((await timeline(page)).serverNowUs - 6 * S);
    await modes('continuous', 'off');
    let mainAt = 0;
    try {
      await page.waitForTimeout(14_000);
      mainAt = Math.round((await timeline(page)).serverNowUs - 5 * S);
    } finally {
      await modes('off', 'continuous');
    }
    const linkTo = (t: number) => `${fixture.origin}/camera/${subOnly}?t=${t}&panel=1`;
    const at = async (t: number, stream: string) => {
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      await expect.poll(async () => Math.abs((await picture(page)).pictureUs - t) < 2 * S, { timeout: 15_000 }).toBe(true);
      await expect.poll(() => archiveStreams(page, subOnly), { timeout: 15_000 }).toEqual([stream]);
    };

    await page.goto(linkTo(subAt));
    await at(subAt, 'sub');
    await followLink(page, linkTo(mainAt));
    await expect(page).toHaveURL(linkTo(mainAt));
    await at(mainAt, 'main');
    // And back to sub's time by Back.
    await page.goBack();
    await expect(page).toHaveURL(linkTo(subAt));
    await at(subAt, 'sub');
    expect(errors).toEqual([]);
  });

  test('a time link between pictures keeps its time through the session ending and signing in again', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    // A session of this test's own, so ending it leaves the other tests' alone.
    type Devices = { items: { id: string }[] };
    const before = new Set((await fixture.api<Devices>('GET', '/devices')).value.items.map((item) => item.id));
    const mine = await fixture.sessionCookie();
    const device = (await fixture.api<Devices>('GET', '/devices')).value.items.find((item) => !before.has(item.id))!;
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([mine]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
    await covered(page);
    // A time between two pictures: the picture shown is a little before it.
    const at = Math.round((await timeline(page)).serverNowUs - 12 * S) + 7;
    const link = `${fixture.origin}/camera/${ids[0]}?t=${at}&panel=1`;
    const opened = async () => {
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      await expect.poll(async () => Math.abs((await picture(page)).pictureUs - at) < 2 * S, { timeout: 15_000 }).toBe(true);
    };
    await page.goto(link);
    await opened();
    expect((await picture(page)).pictureUs).not.toBe(at);
    await expect(page).toHaveURL(link);

    // The session ends on the server; the page finds out when it is shown again.
    await fixture.api('DELETE', '/devices/' + device.id);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(sheet).toBeVisible({ timeout: 15_000 });
    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0, { timeout: 15_000 });

    // Back where the link put it, paused, with the same time in the address.
    await opened();
    await page.waitForTimeout(1_500);
    await expect(page).toHaveURL(link);
    expect(errors.filter((error) => !/status of 401\b/.test(error))).toEqual([]);
  });

  // Last: it removes cameras from the fixture.
  test('focus moves to the list when the focused filter goes, and the screen behind the open list is inert', async ({ context, page, browserName }) => {
    await open(context, page);
    const errors = errorsOf(page, browserName, fixture.origin);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await expect(nameButton(page)).toBeVisible();
    const inert = () => page.evaluate(() => document.querySelector('main[data-screen]')!.closest('[inert]') !== null);
    expect(await inert()).toBe(false);
    await page.keyboard.press('c');
    await expect(page.locator('[data-switcher-filter]')).toBeFocused();
    expect(await inert()).toBe(true);

    // Five cameras removed: seven left, too few for the filter, which goes with focus in it.
    for (const name of ['Loft', 'Pond', 'Workshop', 'Shed', 'Café terrace']) {
      await fixture.removeCamera(fixture.cameras.findIndex((camera) => camera.id === off[name]));
    }
    await expect(rows(page)).toHaveCount(LISTED - 5);
    await expect(page.locator('[data-switcher-filter]')).toHaveCount(0);
    await expect(page.locator('[data-switcher] [role="listbox"]')).toBeFocused();
    // The keys still work, and Esc gives focus back to the name with nothing inert.
    await page.keyboard.press('ArrowDown');
    await expect(page.locator('[data-switcher-row][aria-selected="true"]')).toHaveCount(1);
    await page.keyboard.press('Escape');
    await expect(layer(page)).toHaveCount(0);
    await expect(nameButton(page)).toBeFocused();
    expect(await inert()).toBe(false);
    expect(errors).toEqual([]);
  });
});
