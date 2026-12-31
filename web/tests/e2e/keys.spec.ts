import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { KEY_SECTIONS } from '../../src/ui/keys';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Keys and the cheat sheet ("Keyboard and the cheat sheet"), in Chrome and WebKit, against the
// fixture server with events. Every context goes through useLoopbackApp before its first page, and every browser is the
// project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. The assertions are on the address,
// attributes and focus. The owner's screenshots (last test) are taken with the media socket blocked in the test, so
// no tile has a picture: no camera video is in any of them.
//
// The grid's and the camera's rows of the key table are checked here where their handlers act on the page (the pure
// parts, row by row, are tests/keys.test.ts); the events player's and the camera's [ ] with real events are in
// events-browser.spec.ts, which has them.

const S = 1_000_000;
const shots = fileURLToPath(new URL('../../../web/test-results/shots/ui-p9/', import.meta.url));

const sheet = (page: Page) => page.locator('[data-keys-sheet]');
const sections = (page: Page) => page.locator('[data-keys-section]').evaluateAll((items) => items.map((item) => ({
  screen: item.getAttribute('data-keys-section'), current: item.hasAttribute('data-keys-current'),
})));
const screen = (page: Page) => page.locator('[data-camera-screen]');
const path = (page: Page) => new URL(page.url()).pathname;
const query = (page: Page) => new URL(page.url()).searchParams;
const span = async (page: Page) => Number(await screen(page).getAttribute('data-view-span-us'));

/** Page errors, console errors and content-policy violations, from before the first page load. */
async function watch(page: Page) {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    // WebKit's line for a media socket closed before it opened (leaving a screen while it connects) is the app's choice.
    if (message.type() === 'error' && !/WebSocket is closed before the connection is established/.test(message.text())) errors.push(`console: ${message.text()}`);
  });
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __csp?: string[] }).__csp = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    expect(await page.evaluate(() => (window as Window & { __csp?: string[] }).__csp ?? []), where).toEqual([]);
    expect(errors, where).toEqual([]);
  };
}

/** A text field put on the page by the test, focused: every key typed goes into it. */
async function typingField(page: Page) {
  await page.evaluate(() => {
    const input = document.createElement('input');
    input.type = 'text';
    input.setAttribute('data-test-field', '');
    input.setAttribute('aria-label', 'test field');
    document.body.append(input);
    input.focus();
  });
  return page.locator('[data-test-field]');
}

test.describe('Keys and the cheat sheet', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let first: string;

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    cookie = await fixture.sessionCookie();
    first = fixture.cameras[0].id;
    // Settings shows the cameras' stills: wait for the server's first look at them, so no page meets its 503.
    await fixture.picturesReadable();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
  }

  /** The grid with its tiles drawn, in the number keys' order. */
  async function grid(page: Page, count = 2) {
    await page.goto(`${fixture.origin}/`);
    await expect(page.locator('a.tile')).toHaveCount(count);
    const tiles = await page.locator('a.tile').evaluateAll((items) => items.map((item) => [item.getAttribute('data-camera'), item.getAttribute('aria-keyshortcuts')] as const));
    const place = (key: string | null) => (key === '0' ? 10 : Number(key));
    return tiles.sort((a, b) => place(a[1]) - place(b[1])).map(([id]) => id!);
  }

  /** The camera with its timeline up and its track a slider (footage known), live. */
  async function camera(page: Page, id: string) {
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await expect(page.locator('[data-track-slider]')).toBeVisible({ timeout: 30_000 });
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
  }

  test('? opens and closes the sheet on every screen, that screen’s sections first and highlighted; Esc closes it and the focus goes back', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const places: { readonly go: () => Promise<void>; readonly current: readonly string[]; readonly focus: string }[] = [
      { go: async () => { await grid(page); }, current: ['grid'], focus: 'a.tile' },
      { go: async () => { await page.goto(`${fixture.origin}/?ov=1`); await expect(page.locator('[data-overview-toggle]')).toHaveAccessibleName('Hide all-cameras timeline'); }, current: ['grid', 'overview'], focus: '[data-overview-toggle]' },
      { go: () => camera(page, first), current: ['camera', 'timeline'], focus: '[data-more]' },
      { go: async () => { await page.goto(`${fixture.origin}/events`); await expect(page.locator('main[data-screen="events"]')).toBeVisible(); }, current: ['events', 'player'], focus: '[data-events-tab]' },
      { go: async () => { await page.goto(`${fixture.origin}/settings`); await expect(page.locator('main[data-screen="settings"]')).toBeVisible(); }, current: ['settings'], focus: 'a.settings-link' },
    ];
    for (const place of places) {
      await place.go();
      const from = page.locator(place.focus).first();
      await from.focus();
      await page.keyboard.press('?');
      await expect(sheet(page), place.current.join()).toBeVisible();
      await expect(sheet(page)).toBeFocused();
      const shown = await sections(page);
      expect(shown.slice(0, place.current.length), place.current.join()).toEqual(place.current.map((screen) => ({ screen, current: true })));
      expect(shown.filter((each) => each.current)).toHaveLength(place.current.length);
      // Every section of the table, each once (this server has events).
      expect(shown.map((each) => each.screen).sort()).toEqual(KEY_SECTIONS.map((section) => section.screen).sort());
      // Everything behind it is inert while it is up.
      expect(await page.locator('main[data-screen]').evaluate((main) => main.closest('[inert]') !== null)).toBe(true);
      await page.keyboard.press('?');
      await expect(sheet(page)).toHaveCount(0);
      await expect(from, `${place.current.join()}: the focus goes back`).toBeFocused();
      await page.keyboard.press('?');
      await expect(sheet(page)).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(sheet(page)).toHaveCount(0);
      await expect(from).toBeFocused();
    }
    // Tab stays inside it: its one control, the close button, over and over.
    await page.keyboard.press('?');
    for (let i = 0; i < 3; i++) {
      await page.keyboard.press('Tab');
      await expect(page.locator('[data-keys-close]')).toBeFocused();
    }
    await page.keyboard.press('Shift+Tab');
    await expect(page.locator('[data-keys-close]')).toBeFocused();
    await page.keyboard.press('Enter');
    await expect(sheet(page)).toHaveCount(0);
    await policy('every screen');
  });

  test('Settings → This device and the camera’s ⋯ open it; on a phone the ⋯ is the way, and lists the keys for a keyboard', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/device`);
    const button = page.locator('[data-keys-show]');
    await button.click();
    await expect(sheet(page)).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await expect(button).toBeFocused();
    // A click on the scrim closes it too.
    await button.click();
    await page.mouse.click(10, 890);
    await expect(sheet(page)).toHaveCount(0);

    // The camera's ⋯, with the actions on a wide dock: Keyboard shortcuts, the focus back on ⋯ when it closes.
    await camera(page, first);
    const more = page.locator('[data-dock-actions] [data-more]');
    await more.click();
    await expect(page.locator('[data-dock-menu="more"]')).toBeVisible();
    await expect(page.locator('[data-more-keys]')).toContainText('Keyboard shortcuts');
    await page.locator('[data-more-keys]').click();
    await expect(sheet(page)).toBeVisible();
    await expect(page.locator('[data-dock-menu="more"]')).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await expect(more).toBeFocused();

    // A phone in portrait: the camera's ⋯ opens the sheet from the bottom edge.
    await page.setViewportSize({ width: 390, height: 844 });
    await grid(page);
    await camera(page, first);
    // Phone portrait drops the zoom slider's row, so ⋯ sits with the actions.
    await expect(page.locator('[data-dock-zoom]')).toHaveCount(0);
    await expect(page.locator('[data-dock-actions] [data-more]')).toBeVisible();
    await page.locator('[data-more]').click();
    await page.locator('[data-more-keys]').click();
    await expect(sheet(page)).toBeVisible();
    const box = (await sheet(page).boundingBox())!;
    expect(Math.round(box.y + box.height)).toBe(844);
    expect(Math.round(box.width)).toBe(390);
    await page.locator('[data-keys-close]').click();
    await expect(sheet(page)).toHaveCount(0);
    await policy('buttons');
  });

  test('with the sheet open no key reaches the screen behind it, and typing in a field no key acts', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await grid(page);
    await page.keyboard.press('?');
    for (const key of ['1', 't', 'v', 'i', 'f']) await page.keyboard.press(key);
    await expect(sheet(page)).toBeVisible();
    expect(path(page)).toBe('/');
    expect(query(page).has('ov')).toBe(false);
    expect(await page.evaluate(() => document.fullscreenElement)).toBeNull();
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);

    // A field on the grid: 1, t, ? and v are typed into it.
    const field = await typingField(page);
    await page.keyboard.type('1t?v');
    await expect(field).toHaveValue('1t?v');
    await expect(sheet(page)).toHaveCount(0);
    expect(path(page)).toBe('/');
    expect(query(page).has('ov')).toBe(false);

    // The camera: the sheet keeps T, Esc, C, the digits, − and the transport from the screen.
    await camera(page, first);
    const spanBefore = await span(page);
    await page.keyboard.press('?');
    for (const key of ['t', 'c', '2', '-', 'ArrowLeft', 'r', 'g', 'Space']) await page.keyboard.press(key);
    await expect(sheet(page)).toBeVisible();
    await expect(page.locator('[data-switcher-layer]')).toHaveCount(0);
    expect(path(page)).toBe(`/camera/${first}`);
    expect(query(page).get('panel')).toBe('1');
    expect(await span(page)).toBe(spanBefore);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    // Esc closes the sheet, the topmost layer, and nothing else: the panel stays up.
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    expect(query(page).get('panel')).toBe('1');

    // Over the camera list (a layer of its own), ? opens the sheet above it; Esc closes the sheet, then the list.
    await page.keyboard.press('c');
    await expect(page.locator('[data-switcher-layer]')).toBeVisible();
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await expect(page.locator('[data-switcher-layer]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-switcher-layer]')).toHaveCount(0);
    expect(path(page)).toBe(`/camera/${first}`);

    // Events: P, V, A, C and X wait while the sheet is open.
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('main[data-screen="events"]')).toBeVisible();
    const before = page.url();
    await page.keyboard.press('?');
    for (const key of ['p', 'v', 'a', 'x', 'c']) await page.keyboard.press(key);
    await expect(page.locator('[data-cameras-menu]')).toHaveCount(0);
    expect(page.url()).toBe(before);
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await policy('the sheet open');
  });

  test('the grid’s keys, from the table: each does what its row says', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const rows = KEY_SECTIONS.find((section) => section.screen === 'grid')!.entries.map((entry) => entry.id);
    const checked = new Set<string>();
    const order = await grid(page);

    // 1–0: the cameras in the order drawn.
    await page.keyboard.press('2');
    await expect.poll(() => path(page)).toBe(`/camera/${order[1]}`);
    await grid(page);
    checked.add('grid.open');

    // Enter and Space on a focused tile open its camera.
    for (const key of ['Enter', ' ']) {
      await page.locator(`a.tile[data-camera="${order[1]}"]`).focus();
      await page.keyboard.press(key);
      await expect.poll(() => path(page)).toBe(`/camera/${order[1]}`);
      await grid(page);
    }
    checked.add('grid.tile');

    // T on and off; Esc closes it.
    await page.keyboard.press('t');
    await expect.poll(() => query(page).get('ov')).toBe('1');
    await page.keyboard.press('t');
    await expect.poll(() => query(page).has('ov')).toBe(false);
    checked.add('grid.overview');
    await page.keyboard.press('t');
    await expect.poll(() => query(page).get('ov')).toBe('1');
    await page.locator('main[data-screen="grid"]').focus();
    await page.keyboard.press('Escape');
    await expect.poll(() => query(page).has('ov')).toBe(false);
    checked.add('grid.overview-close');

    // F: full screen and back, where the browser has it; nothing where it has none.
    const available = await page.evaluate(() => document.fullscreenEnabled);
    await page.keyboard.press('f');
    await expect.poll(() => page.evaluate(() => document.fullscreenElement !== null)).toBe(available);
    await page.keyboard.press('f');
    await expect.poll(() => page.evaluate(() => document.fullscreenElement !== null)).toBe(false);
    checked.add('grid.full-screen');

    // I: the readout on and off, by its switch kept on this device.
    const readout = () => page.evaluate(() => localStorage.getItem('sw.grid.readout'));
    await page.keyboard.press('i');
    await expect.poll(readout).toBe('1');
    await page.keyboard.press('i');
    await expect.poll(readout).toBe('0');
    checked.add('grid.readout');

    // B: boxes, and W: how the tiles show their pictures, both kept on this device.
    const boxes = () => page.evaluate(() => localStorage.getItem('sw.device.boxes'));
    await page.keyboard.press('b');
    await expect.poll(boxes).toBe('false');
    await page.keyboard.press('b');
    await expect.poll(boxes).toBe('true');
    checked.add('grid.boxes');
    const whole = () => page.evaluate(() => Object.keys(localStorage).filter((key) => key.startsWith('sw.grid.')).some((key) => localStorage.getItem(key)!.includes('"whole"')));
    await page.keyboard.press('w');
    await expect.poll(whole).toBe(true);
    await page.keyboard.press('w');
    await expect.poll(whole).toBe(false);
    checked.add('grid.fit');

    // V: Events.
    await page.keyboard.press('v');
    await expect.poll(() => path(page)).toBe('/events');
    checked.add('grid.events');

    // A: Arrange (its own keys are grid-arrange.spec's, row by row tests/keys.test.ts). While arranging the
    // grid's keys are Arrange's, and the sheet goes over it: its Esc closes the sheet, the next one cancels arranging.
    await grid(page);
    const bar = page.locator('[data-arrange-bar]');
    await page.keyboard.press('a');
    await expect(bar).toBeVisible();
    await page.keyboard.press('t');
    await page.keyboard.press('v');
    await page.keyboard.press('1');
    await expect.poll(() => path(page)).toBe('/');
    expect(query(page).has('ov')).toBe(false);
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    // Arranging, the sheet marks the Arranging section first, then the grid's.
    expect((await sections(page)).filter((each) => each.current).map((each) => each.screen)).toEqual(['arrange', 'grid']);
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await expect(bar).toBeVisible();
    await page.locator('a.tile').first().focus();
    await page.keyboard.press('Escape');
    await expect(bar).toHaveCount(0);
    checked.add('grid.arrange');

    // W: Fill or Whole for the tiles. B: the boxes. Both kept on this device.
    const kept = () => page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort()));
    for (const [key, id] of [['w', 'grid.fit'], ['b', 'grid.boxes']] as const) {
      const before = await kept();
      await page.keyboard.press(key);
      await expect.poll(kept, { message: id }).not.toBe(before);
      await page.keyboard.press(key);
      checked.add(id);
    }

    // Space and [ ] at a recorded time are grid-steps.spec's; the drag and the ⌘ scroll are tile-select's and tile-wheel's.
    for (const id of ['grid.play', 'grid.step', 'grid.part']) checked.add(id);
    expect(rows.filter((id) => !checked.has(id))).toEqual([]);
    await policy('grid keys');
  });

  test('Settings’ keys: ⌘, from anywhere, also while typing, and not signed out; ⌘F its search; Esc on a phone’s section page', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await grid(page);
    const field = await typingField(page);
    await field.press('ControlOrMeta+Comma');
    await expect.poll(() => path(page)).toBe('/settings');
    const search = page.locator('[data-settings-search]');
    await page.locator('h1').first().focus();
    await page.keyboard.press('ControlOrMeta+f');
    await expect(search).toBeFocused();
    // On a phone a section is a page of its own: Esc goes back to the list.
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(`${fixture.origin}/settings/device`);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    await page.keyboard.press('Escape');
    await expect.poll(() => path(page)).toBe('/settings');
    await expect(page.locator('[data-settings-root]')).toBeVisible();
    await policy('settings keys');

    // Signed out, ⌘, stays on the sign-in screen.
    await context.clearCookies();
    await page.goto(`${fixture.origin}/`);
    await expect(page.locator('main[data-screen="sign-in"]')).toBeVisible();
    await page.keyboard.press('ControlOrMeta+Comma');
    await page.waitForTimeout(300);
    expect(path(page)).not.toBe('/settings');
    await expect(page.locator('main[data-screen="sign-in"]')).toBeVisible();
  });

  test('the camera’s keys this package adds: − = 0 the timeline’s zoom, 0 and − with it down, [ ], F, and the track as a slider', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    const order = await grid(page);
    await camera(page, order[0]);

    // − = (+) 0: out 1.6 times, in, in, back to 1 h; the camera stays.
    expect(await span(page)).toBe(3600 * S);
    await page.keyboard.press('-');
    await expect.poll(() => span(page)).toBe(5760 * S);
    await page.keyboard.press('=');
    await expect.poll(() => span(page)).toBe(3600 * S);
    await page.keyboard.press('+');
    await expect.poll(() => span(page)).toBe(2250 * S);
    await page.keyboard.press('0');
    await expect.poll(() => span(page)).toBe(3600 * S);
    expect(path(page)).toBe(`/camera/${order[0]}`);

    // [ ] without an event: ] from a recorded time goes live, [ does nothing.
    await page.keyboard.press('ArrowLeft');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await page.keyboard.press(']');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await page.keyboard.press('[');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');

    // The track: Tab reaches it as a slider; ↓ 10 s back, ↑ forward again (to live); a press on it keeps the focus away.
    const track = page.locator('[data-track-slider]');
    await expect(track).toHaveAttribute('role', 'slider');
    await expect(track).toHaveAttribute('aria-valuetext', 'Live');
    await track.focus();
    await page.keyboard.press('ArrowDown');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(track).not.toHaveAttribute('aria-valuetext', 'Live');
    const playhead = async () => Number(await screen(page).getAttribute('data-playhead-us'));
    const back = await playhead();
    expect(await page.evaluate(() => document.activeElement?.hasAttribute('data-track-slider') ?? false)).toBe(true);
    // ↑: forward again, to live or 10 s on (the fixture's footage may be shorter than 10 s, so ↓ stopped at its start).
    await page.keyboard.press('ArrowUp');
    await expect.poll(async () => (await screen(page).getAttribute('data-timeline')) === 'live' || (await playhead()) > back).toBe(true);
    // ← and → with the focus on the track move it as anywhere on the screen: back, then forward again;
    // the focus stays on it.
    const onTrack = () => page.evaluate(() => document.activeElement?.hasAttribute('data-track-slider') ?? false);
    const before = (await screen(page).getAttribute('data-timeline')) === 'live' ? null : await playhead();
    await page.keyboard.press('ArrowLeft');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    if (before !== null) await expect.poll(playhead).toBeLessThan(before);
    const left = await playhead();
    expect(await onTrack()).toBe(true);
    await page.keyboard.press('ArrowRight');
    await expect.poll(async () => (await screen(page).getAttribute('data-timeline')) === 'live' || (await playhead()) > left).toBe(true);
    expect(await onTrack()).toBe(true);
    await page.locator('[data-more]').focus();
    const box = (await track.boundingBox())!;
    await page.mouse.click(box.x + box.width * 0.9, box.y + box.height / 2);
    expect(await page.evaluate(() => document.activeElement?.hasAttribute('data-track-slider') ?? false)).toBe(false);
    await page.keyboard.press('g');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');

    // F: full screen and back, where the browser has it. Going in takes the timeline down; T brings it back.
    await page.locator('main[data-screen]').focus();
    const available = await page.evaluate(() => document.fullscreenEnabled);
    await page.keyboard.press('f');
    await expect.poll(() => page.evaluate(() => document.fullscreenElement !== null)).toBe(available);
    await expect.poll(() => query(page).has('panel')).toBe(!available);
    await page.keyboard.press('f');
    await expect.poll(() => page.evaluate(() => document.fullscreenElement !== null)).toBe(false);
    if (available) await page.keyboard.press('t');
    await expect.poll(() => query(page).has('panel')).toBe(true);

    // The timeline down: − does nothing, 2 is the second camera; with two cameras 0 is nobody.
    await page.keyboard.press('t');
    await expect.poll(() => query(page).has('panel')).toBe(false);
    const down = await span(page);
    await page.keyboard.press('-');
    await page.keyboard.press('0');
    expect(await span(page)).toBe(down);
    expect(path(page)).toBe(`/camera/${order[0]}`);
    await page.keyboard.press('2');
    await expect.poll(() => path(page)).toBe(`/camera/${order[1]}`);
    await policy('camera keys');
  });

  test('the sheet opened over the camera list owns the focus: Tab stays in it, Close works, and the list has the focus back', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await camera(page, first);
    const list = page.locator('[data-switcher-layer]');
    await page.keyboard.press('c');
    await expect(list).toBeVisible();
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    await expect(sheet(page)).toBeFocused();
    // The sheet is above the list, and the list is inert under it.
    expect(await list.evaluate((layer) => layer.closest('[inert]') !== null || layer.hasAttribute('inert'))).toBe(true);
    for (let i = 0; i < 3; i++) {
      await page.keyboard.press('Tab');
      await expect(page.locator('[data-keys-close]')).toBeFocused();
    }
    await page.keyboard.press('Shift+Tab');
    await expect(page.locator('[data-keys-close]')).toBeFocused();
    // Close takes a click: nothing is drawn over it, and it is not inert.
    const close = (await page.locator('[data-keys-close]').boundingBox())!;
    expect(await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.closest('[data-keys-close]') !== null, { x: close.x + close.width / 2, y: close.y + close.height / 2 })).toBe(true);
    await page.locator('[data-keys-close]').click({ timeout: 5_000 });
    await expect(sheet(page)).toHaveCount(0);
    // The list is the topmost again: it has the focus, is no longer inert, and its Esc closes it.
    await expect(list).toBeVisible();
    await expect.poll(() => page.evaluate(() => document.activeElement?.closest('[data-switcher-layer]') != null)).toBe(true);
    expect(await list.evaluate((layer) => layer.closest('[inert]') !== null)).toBe(false);
    await page.keyboard.press('Escape');
    await expect(list).toHaveCount(0);
    expect(path(page)).toBe(`/camera/${first}`);
    await policy('stacked');
  });

  test('the session ending with the sheet open closes it, and the signed-out dialog alone has the keys', async ({ context, page }) => {
    // Its own session, so revoking it leaves the other tests' cookie alone.
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await grid(page);
    await page.locator('a.tile').first().focus();
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    const signedOut = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(signedOut).toBeVisible({ timeout: 10_000 });
    await expect(sheet(page)).toHaveCount(0);
    // The focus is in the signed-out dialog, which is not inert; the screen behind it is.
    await expect.poll(() => page.evaluate(() => document.activeElement?.closest('[role="dialog"]') != null)).toBe(true);
    expect(await signedOut.evaluate((dialog) => dialog.closest('[inert]') !== null)).toBe(false);
    expect(await page.locator('a.tile').first().evaluate((tile) => tile.closest('[inert]') !== null)).toBe(true);
    // ? and Tab: no sheet, and the focus stays in the dialog.
    await page.keyboard.press('?');
    await expect(sheet(page)).toHaveCount(0);
    for (let i = 0; i < 4; i++) {
      await page.keyboard.press('Tab');
      expect(await page.evaluate(() => document.activeElement?.closest('[role="dialog"]') != null)).toBe(true);
    }
    await expect(signedOut).toBeVisible();
  });

  test('⌘, waits while the camera list, a dock menu or the sheet is open, and works on the screen alone', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await camera(page, first);
    await page.keyboard.press('c');
    await expect(page.locator('[data-switcher-layer]')).toBeVisible();
    await page.keyboard.press('ControlOrMeta+Comma');
    await page.waitForTimeout(300);
    expect(path(page)).toBe(`/camera/${first}`);
    await expect(page.locator('[data-switcher-layer]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-switcher-layer]')).toHaveCount(0);

    await page.keyboard.press('e');
    await expect(page.locator('[data-dock-menu="save"]')).toBeVisible();
    await page.keyboard.press('ControlOrMeta+Comma');
    await page.waitForTimeout(300);
    expect(path(page)).toBe(`/camera/${first}`);
    await expect(page.locator('[data-dock-menu="save"]')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-dock-menu="save"]')).toHaveCount(0);

    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    await page.keyboard.press('ControlOrMeta+Comma');
    await page.waitForTimeout(300);
    expect(path(page)).toBe(`/camera/${first}`);
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);

    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('ControlOrMeta+Comma');
    await expect.poll(() => path(page)).toBe('/settings');
    await policy('⌘, behind layers');
  });

  test('a held Esc over the sheet above a dock menu closes the sheet alone; a modified arrow moves nothing in the menu or the Settings sidebar', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await camera(page, first);
    const menu = page.locator('[data-dock-menu="save"]');
    await page.keyboard.press('e');
    await expect(menu).toBeVisible();
    const focused = () => page.evaluate(() => {
      const items = [...document.querySelectorAll('[data-dock-menu="save"] button:not(:disabled)')];
      return items.indexOf(document.activeElement as Element);
    });
    await expect.poll(focused).toBe(0);
    // Modified arrows move nothing; a plain one moves.
    for (const key of ['Alt+ArrowDown', 'Shift+ArrowDown', 'ControlOrMeta+ArrowDown']) {
      await page.keyboard.press(key);
      expect(await focused(), key).toBe(0);
      await expect(menu).toBeVisible();
    }
    await page.keyboard.press('ArrowDown');
    await expect.poll(focused).toBe(1);

    // The sheet over the menu, and Esc held down: its first press closes the sheet, its repeats nothing.
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    await page.keyboard.down('Escape');
    for (let i = 0; i < 4; i++) await page.keyboard.down('Escape');
    await page.keyboard.up('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await expect(menu).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    expect(query(page).get('panel')).toBe('1');

    // The Settings sidebar: ↓ opens the next section; with a modifier, nothing.
    await page.goto(`${fixture.origin}/settings`);
    const links = page.locator('a[data-settings-link]');
    await expect(links.first()).toBeVisible();
    await links.first().focus();
    const start = path(page);
    for (const key of ['Alt+ArrowDown', 'Shift+ArrowDown', 'ControlOrMeta+ArrowDown']) {
      await page.keyboard.press(key);
      await page.waitForTimeout(200);
      expect(path(page), key).toBe(start);
      await expect(links.first()).toBeFocused();
    }
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => path(page)).not.toBe(start);
    await policy('held and modified keys');
  });

  test('Close clicked on the sheet over Save clip or Events’ Cameras menu closes the sheet alone, and the menu has its focus back', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await camera(page, first);
    const save = page.locator('[data-dock-menu="save"]');
    await page.keyboard.press('e');
    await expect(save).toBeVisible();
    const saveItem = () => page.evaluate(() => [...document.querySelectorAll('[data-dock-menu="save"] button:not(:disabled)')].indexOf(document.activeElement as Element));
    // It starts on the first length, after the two snapshots.
    await page.keyboard.press('ArrowDown');
    await expect.poll(saveItem).toBe(3);
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    await page.locator('[data-keys-close]').click();
    await expect(sheet(page)).toHaveCount(0);
    await expect(save).toBeVisible();
    await expect.poll(saveItem).toBe(3);
    await page.keyboard.press('Escape');
    await expect(save).toHaveCount(0);

    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-scroll]')).toBeVisible({ timeout: 30_000 });
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('c');
    const cams = page.locator('[data-cameras-menu]');
    await expect(cams).toBeVisible();
    const option = () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.closest<HTMLElement>('[data-cameras-menu] [data-camera-option]')?.dataset.cameraOption ?? null);
    await expect.poll(option).toBe('all');
    await page.keyboard.press('?');
    await expect(sheet(page)).toBeVisible();
    await page.locator('[data-keys-close]').click();
    await expect(sheet(page)).toHaveCount(0);
    await expect(cams).toBeVisible();
    await expect.poll(option).toBe('all');
    await page.keyboard.press('Escape');
    await expect(cams).toHaveCount(0);
    await policy('Close over a menu');
  });

  /** A key sent to the focused element as a script would: held down (`repeat`) or in the middle of composing text. */
  async function sendKey(page: Page, key: string, init: { repeat?: boolean; isComposing?: boolean }) {
    await page.evaluate(({ key, init }) => {
      const target = document.activeElement ?? document.body;
      target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }));
    }, { key, init });
  }

  test('the Arrange size picker is a layer: ⌘, waits while it is open, and a modified, held or composing arrow moves no cell', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await grid(page);
    await page.keyboard.press('a');
    await expect(page.locator('[data-arrange-bar]')).toBeVisible();
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('s');
    const picker = page.locator('[data-span-picker]');
    await expect(picker).toBeVisible();
    const cell = () => page.evaluate(() => {
      const at = (document.activeElement as HTMLElement | null)?.closest<HTMLElement>('[data-span-picker] [data-cs]');
      return at ? `${at.dataset.cs}×${at.dataset.rs}` : null;
    });
    await expect.poll(cell).toBe('1×1');
    await page.keyboard.press('ControlOrMeta+Comma');
    await page.waitForTimeout(300);
    expect(path(page)).toBe('/');
    await expect(picker).toBeVisible();
    for (const key of ['Shift+ArrowRight', 'Alt+ArrowRight', 'ControlOrMeta+ArrowDown']) {
      await page.keyboard.press(key);
      expect(await cell(), key).toBe('1×1');
    }
    await sendKey(page, 'ArrowRight', { isComposing: true });
    await sendKey(page, 'ArrowRight', { repeat: true });
    expect(await cell()).toBe('1×1');
    await page.keyboard.press('ArrowRight');
    await expect.poll(cell).toBe('2×1');
    await page.keyboard.press('Escape');
    await expect(picker).toHaveCount(0);
    // Done (Enter on a tile; on the size button the focus went back to, it would open the picker again).
    await page.locator('a.tile').first().focus();
    await page.keyboard.press('Enter');
    await expect(page.locator('[data-arrange-bar]')).toHaveCount(0);
    await page.keyboard.press('ControlOrMeta+Comma');
    await expect.poll(() => path(page)).toBe('/settings');
    await policy('the size picker');
  });

  test('Shift+Esc and Alt+Esc leave Events’ Cameras menu open; Esc alone closes it', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-scroll]')).toBeVisible({ timeout: 30_000 });
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('c');
    const menu = page.locator('[data-cameras-menu]');
    await expect(menu).toBeVisible();
    for (const key of ['Shift+Escape', 'Alt+Escape']) {
      await page.keyboard.press(key);
      await expect(menu, key).toBeVisible();
    }
    await sendKey(page, 'Escape', { isComposing: true });
    await expect(menu).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await policy('Esc with a modifier');
  });

  test('the camera state selector: a modified or composing arrow moves nothing; a plain one moves the focus', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/cameras`);
    const control = page.locator(`[data-state-control="${first}"]`);
    await expect(control).toBeVisible({ timeout: 30_000 });
    const checked = control.locator('[role="radio"][aria-checked="true"]');
    await checked.focus();
    const focused = () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.dataset.stateOption ?? null);
    const start = await focused();
    expect(start).toBe('active');
    for (const key of ['Shift+ArrowRight', 'Alt+ArrowRight', 'ControlOrMeta+ArrowRight']) {
      await page.keyboard.press(key);
      expect(await focused(), key).toBe(start);
    }
    await sendKey(page, 'ArrowRight', { isComposing: true });
    expect(await focused()).toBe(start);
    await page.keyboard.press('ArrowRight');
    await expect.poll(focused).not.toBe(start);
    // Moving the focus chooses nothing: the camera is still Active.
    await expect(control).toHaveAttribute('data-state', 'active');
    await policy('the state selector');
  });

  test('the all-cameras timeline’s keys: the span slider’s arrows, Home and End, and Enter on a camera’s name', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/?ov=1`);
    const label = page.locator('[data-overview-span]');
    await expect(label).toBeVisible();
    const slider = page.locator('[data-overview-zoom]');
    await slider.focus();
    // Left is the longest span and right the closest, as the Zoom out and Zoom in buttons either side of it.
    await page.keyboard.press('Home');
    await expect(label).toHaveText('24 h');
    await expect(slider).toHaveValue('0');
    // One of its 1000 steps: the span moves, by less than a minute.
    await page.keyboard.press('ArrowRight');
    await expect(slider).toHaveValue('1');
    await page.keyboard.press('ArrowLeft');
    await expect(slider).toHaveValue('0');
    await page.keyboard.press('End');
    await expect(label).toHaveText('1 h');
    await page.locator(`[data-overview-row="${first}"]`).focus();
    await page.keyboard.press('Enter');
    await expect.poll(() => path(page)).toBe(`/camera/${first}`);
    expect(query(page).get('panel')).toBe('1');
    await policy('overview keys');
  });

  test('0 with the timeline up never switches cameras, with ten cameras and the focus on the zoom slider; with it down it opens the tenth', async ({ context, page }) => {
    // Last of the tests on this server: it adds eight cameras (silent, so none sends a picture).
    const silent = await fixture.silentEndpoint();
    for (let i = 3; i <= 10; i++) await fixture.addCamera(`Quiet ${String(i).padStart(2, '0')}`, silent, 'off');
    await open(context, page);
    const policy = await watch(page);
    const order = await grid(page, 10);
    expect(order).toHaveLength(10);
    // The fixture's first camera, which records (the eight added ones do not): the tenth is another.
    const from = first;
    expect(order[9]).not.toBe(from);
    await camera(page, from);
    const zoom = page.locator('[data-zoom-slider]');
    await zoom.focus();
    await page.keyboard.press('0');
    await page.waitForTimeout(400);
    expect(path(page)).toBe(`/camera/${from}`);
    await expect(zoom).toBeFocused();
    // Elsewhere, with the timeline up, 0 is the timeline's 1 h.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('-');
    await expect.poll(() => span(page)).toBeGreaterThan(3600 * S);
    await page.keyboard.press('0');
    await expect.poll(() => span(page)).toBe(3600 * S);
    expect(path(page)).toBe(`/camera/${from}`);
    // With it down, 0 is the tenth camera.
    await page.keyboard.press('t');
    await expect.poll(() => query(page).has('panel')).toBe(false);
    await page.keyboard.press('0');
    await expect.poll(() => path(page)).toBe(`/camera/${order[9]}`);
    await policy('0');
  });

  test('screenshots: the sheet over the grid at 1440×900 and on a phone, with no camera picture', async ({ browser, browserName }) => {
    test.skip(browserName !== 'chromium', 'One set of screenshots, from Chrome.');
    test.setTimeout(180_000);
    // A server of its own with no camera that sends pictures: every camera is on the fixture's silent endpoint (it
    // takes the connection and never answers), so no tile can draw a picture and no camera video is in a screenshot.
    const quiet = await RecorderFixture.start(0, 'h264', false, false, false, { analysis: true });
    try {
      const silent = await quiet.silentEndpoint();
      for (const name of ['Front door', 'Driveway', 'Back garden', 'Garage', 'Side gate', 'Porch']) await quiet.addCamera(name, silent, 'off');
      const context = await browser.newContext();
      await useLoopbackApp(context, quiet.origin);
      await context.addCookies([await quiet.sessionCookie()]);
      const page = await context.newPage();
      await mkdir(shots, { recursive: true });
      for (const [size, file] of [[{ width: 1440, height: 900 }, 'keys-sheet-desktop.png'], [{ width: 390, height: 844 }, 'keys-sheet-phone.png']] as const) {
        await page.setViewportSize(size);
        await page.goto(`${quiet.origin}/`);
        await expect(page.locator('a.tile')).toHaveCount(6);
        // No tile is live: none has had a picture.
        expect(await page.locator('a.tile[data-tone="live"]').count()).toBe(0);
        await page.keyboard.press('?');
        await expect(sheet(page)).toBeVisible();
        await page.waitForTimeout(400);
        await page.screenshot({ path: `${shots}${file}` });
        await page.keyboard.press('Escape');
      }
      await context.close();
    } finally {
      await quiet.close();
    }
  });
});

// [ ] on a server without events: the previous or next break in recording, asked of the server, so
// with the timeline down too. Its own server: the camera stops recording for a while and starts again, which leaves a
// break the coverage shows as a second run.
test.describe('[ ] without events', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let id: string;
  let resumedUs = 0;

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false);
    cookie = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    const runs = async () => {
      const now = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
      const page = await fixture.api<{ items: { start_us: number; end_us: number }[] }>('GET', `/cameras/${id}/coverage?stream=main&start_us=0&end_us=${now}`);
      return page.value.items;
    };
    await expect.poll(async () => (await runs()).length, { timeout: 60_000, message: 'footage recorded' }).toBeGreaterThanOrEqual(1);
    await new Promise((done) => setTimeout(done, 6_000));
    await fixture.setRecordingMode(0, 'off');
    await new Promise((done) => setTimeout(done, 8_000));
    await fixture.setRecordingMode(0, 'continuous');
    await expect.poll(async () => (await runs()).length, { timeout: 60_000, message: 'a second run after the break' }).toBeGreaterThanOrEqual(2);
    const all = await runs();
    resumedUs = all[all.length - 1].start_us;
    // Recorded on past the break, so it is not now.
    await new Promise((done) => setTimeout(done, 5_000));
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('with the timeline down, [ goes to the break in recording and ] from there goes live', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${id}`);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live', { timeout: 30_000 });
    // The camera known (its name in the overlay): the screen's keys wait for it while the page loads.
    await expect(page.locator('#camera-name')).toHaveText(fixture.cameras[0].name, { timeout: 30_000 });
    expect(query(page).has('panel')).toBe(false);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('[');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded', { timeout: 10_000 });
    const playhead = Number(await screen(page).getAttribute('data-playhead-us'));
    expect(Math.abs(playhead - resumedUs)).toBeLessThan(3 * S);
    await page.keyboard.press(']');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live', { timeout: 10_000 });
    await policy('breaks');
  });
});
