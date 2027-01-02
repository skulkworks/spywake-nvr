import { randomUUID } from 'node:crypto';
import { expect, test, type Browser, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The camera screen as the Mac app has it (WEBCAM): the timeline and the events each on their own, the bar over the
// picture with the app's tabs and tools, what fades and what stays, the performance figures, full screen, and the camera
// list. Against a loopback server with two simulated cameras and scripted detections; nothing here saves, opens or
// attaches a picture of a camera: every assertion is on words, attributes and boxes read in the page.

const S = 1_000_000;
type TestWindow = Window & { swCameraPicture?: () => { stats: { drawn: number } | null }; swTestOverlayIdleMs?: number };

const screen = (page: Page) => page.locator('[data-camera-screen]');
const events = (page: Page) => page.locator('[data-events-list]');
const timelineButton = (page: Page) => page.locator('[data-timeline-button]');
const eventsButton = (page: Page) => page.locator('[data-events-button]');
const params = (page: Page) => new URL(page.url()).search;

test.describe('the camera screen’s bars and panels', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  let event: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us + 5 * S;
    await fixture.scriptAnalysis([{ from_us: at, to_us: at + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] }]);
    await expect.poll(async () => {
      const items = (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object&order=desc&limit=50`)).value.items;
      event = items.find((item) => item.end_us != null)!;
      return event !== undefined;
    }, { timeout: 120_000, message: 'one closed event' }).toBe(true);
    await fixture.scriptAnalysis([]);
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(browser: Browser, address: string, size = { width: 1440, height: 900 }, touch = false, idleMs?: number, live = true) {
    const context: BrowserContext = await browser.newContext({ ignoreHTTPSErrors: true, viewport: size, hasTouch: touch });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const page = await context.newPage();
    if (idleMs !== undefined) await page.addInitScript((ms) => { (window as TestWindow).swTestOverlayIdleMs = ms; }, idleMs);
    await page.goto(fixture.origin + address);
    if (live) await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
    return { context, page };
  }

  test('the timeline and the events are two buttons, each with its own state and its own flag in the address', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`);
    await expect(timelineButton(page)).toHaveAttribute('aria-pressed', 'false');
    await expect(eventsButton(page)).toHaveAttribute('aria-pressed', 'false');

    // Events alone: a column beside the picture, full height, and no timeline.
    await eventsButton(page).click();
    await expect(events(page)).toBeVisible();
    await expect(page.locator('[data-event-row]')).toHaveCount(1, { timeout: 15_000 });
    await expect(eventsButton(page)).toHaveAttribute('aria-pressed', 'true');
    await expect(timelineButton(page)).toHaveAttribute('aria-pressed', 'false');
    await expect(page.locator('[data-camera-dock]')).toHaveCount(0);
    await expect.poll(() => params(page)).toBe('?events=1');
    const boxes = () => page.evaluate(() => ['.stage', '[data-events]'].map((s) => {
      const r = document.querySelector(`[data-camera-screen] ${s}`)!.getBoundingClientRect();
      return [r.x, r.y, r.width, r.height];
    }));
    await expect.poll(boxes, { message: 'the column has slid in' }).toEqual([[0, 0, 1080, 900], [1080, 0, 360, 900]]);

    // Both, then the timeline alone: each leaves the other as it is.
    await timelineButton(page).click();
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await expect(events(page)).toBeVisible();
    await expect.poll(() => params(page)).toBe('?panel=1&events=1');
    await page.keyboard.press('v');
    await expect(events(page)).toHaveCount(0);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await expect.poll(() => params(page)).toBe('?panel=1');

    // A switch of camera keeps each as it is.
    await page.keyboard.press('v');
    await page.keyboard.press('2');
    await expect(screen(page)).toHaveAttribute('data-camera', fixture.cameras[1].id);
    expect(params(page)).toBe('?panel=1&events=1');
    await context.close();
  });

  test('an older link with panel=1 opens the timeline alone', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}?panel=1`);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await expect(events(page)).toHaveCount(0);
    expect(params(page)).toBe('?panel=1');
    await context.close();
  });

  test('Esc takes one step at a time: the zoom, the timeline, the events, then back', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}?panel=1&events=1`);
    await expect(events(page)).toBeVisible();
    await page.keyboard.press('ControlOrMeta+ArrowUp');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'true');
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveAttribute('data-zoomed', 'false');
    expect(params(page)).toBe('?panel=1&events=1');
    await page.keyboard.press('Escape');
    await expect.poll(() => params(page)).toBe('?events=1');
    await page.keyboard.press('Escape');
    await expect.poll(() => params(page)).toBe('');
    await expect(screen(page)).toHaveAttribute('data-camera', id);
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await context.close();
  });

  test('a mouse click on the picture does nothing; a finger’s tap brings the timeline up and takes it down', async ({ browser }) => {
    const mouse = await open(browser, `/camera/${id}`);
    await mouse.page.mouse.click(700, 650);
    await mouse.page.waitForTimeout(500);
    await expect(screen(mouse.page)).toHaveAttribute('data-panel', 'down');
    expect(params(mouse.page)).toBe('');
    await mouse.context.close();

    const finger = await open(browser, `/camera/${id}`, { width: 1180, height: 820 }, true);
    await finger.page.touchscreen.tap(600, 500);
    await expect(screen(finger.page)).toHaveAttribute('data-panel', 'up');
    await expect(events(finger.page)).toHaveCount(0);
    await finger.page.touchscreen.tap(600, 400);
    await expect(screen(finger.page)).toHaveAttribute('data-panel', 'down');
    await finger.context.close();
  });

  test('an event opened with the timeline down leaves it down, with Go live on the picture as the way back', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}?events=1`);
    await page.locator('[data-event-row]').first().click();
    await expect(screen(page)).toHaveAttribute('data-selected-event', event.id);
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(page.locator('[data-camera-dock]')).toHaveCount(0);
    await expect(events(page)).toBeVisible();
    await expect.poll(() => params(page)).toBe(`?ev=${event.id}&pick=row&events=1`);
    // The play bar, and Go live in it, shows while the mouse is over the picture.
    await page.mouse.move(600, 300);
    await page.mouse.move(620, 310);
    await page.locator('[data-picture-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live');
    await context.close();
  });

  test('with the timeline off Snapshot and Save are in the bar over the picture, live and recorded, and an open Save menu keeps it there', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}?events=1`);
    const bar = page.locator('[data-play-bar]');
    const buttons = () => bar.locator('button:not([role])').evaluateAll((all) => all.map((each) => each.getAttribute('aria-label')));
    await expect(bar).toHaveAttribute('data-play-bar', 'hidden');
    await page.mouse.move(600, 300);
    await page.mouse.move(620, 310);
    await expect(bar).toHaveAttribute('data-play-bar', 'shown');
    expect(await buttons()).toEqual(['Snapshot', 'Save']);
    await page.mouse.down();
    await expect(bar).toHaveAttribute('data-play-bar', 'hidden');
    await page.mouse.up();
    await page.locator('[data-event-row]').first().click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await page.mouse.move(600, 300);
    await page.mouse.move(620, 310);
    await expect(bar.locator('[data-bar-line]')).toBeVisible();
    expect((await buttons()).map((each) => each?.replace(/^Go live.*/, 'Go live'))).toEqual([expect.stringMatching(/^(Play|Pause)$/), 'Snapshot', 'Save', 'Go live']);
    await bar.locator('[data-save]').click();
    await expect(bar.locator('[data-save-event]')).toBeFocused();
    // Away from the picture the bar would go at once.
    await page.mouse.move(1430, 890);
    await page.waitForTimeout(400);
    await expect(bar).toHaveAttribute('data-play-bar', 'shown');
    await page.keyboard.press('Escape');
    await expect(bar.locator('[role="menu"]')).toHaveCount(0);
    await expect(page.locator('[data-camera-dock]')).toHaveCount(0);
    await context.close();
  });

  test('on a phone held upright a camera opens with the timeline and the events under it, and one switched to keeps them as they were', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`, { width: 390, height: 844 }, true);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await expect(events(page)).toBeVisible();
    await expect.poll(() => params(page)).toBe('?panel=1');
    // The events come with the timeline: no button of their own, and V does nothing.
    await expect(eventsButton(page)).toHaveCount(0);
    await page.keyboard.press('v');
    await page.waitForTimeout(300);
    expect(params(page)).toBe('?panel=1');
    await expect(events(page)).toBeVisible();
    // Taken down, it stays down on the next camera.
    await timelineButton(page).tap();
    await expect.poll(() => params(page)).toBe('');
    await page.keyboard.press('2');
    await expect(screen(page)).toHaveAttribute('data-camera', fixture.cameras[1].id);
    await page.waitForTimeout(500);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    expect(params(page)).toBe('');
    await context.close();
  });

  test('a one-letter name keeps a 44 × 44 button on a phone', async ({ browser }) => {
    const was = fixture.cameras[0].name;
    await fixture.rename(0, 'A');
    try {
      const { context, page } = await open(browser, `/camera/${id}`, { width: 390, height: 844 }, true);
      const button = page.locator('[data-switcher-button]');
      await expect(button.locator('.label')).toHaveText('A');
      const box = (await button.boundingBox())!;
      expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(43.5);
      await context.close();
    } finally {
      await fixture.rename(0, was);
    }
  });

  test('on a phone held sideways the row is the Mac’s order, the stream and the state before the tools, and the timeline starts down', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`, { width: 844, height: 390 }, true);
    const order = await page.evaluate(() => [['stream', '[data-stream-chip]'], ['boxes', '[data-boxes-button]'], ['performance', '[data-performance-button]'],
      ['full screen', '[data-full-screen-button]'], ['timeline', '[data-timeline-button]'], ['state', '[data-state-chip]']]
      .flatMap(([name, s]) => { const e = document.querySelector(`.overlay ${s}`); return e ? [{ name, x: e.getBoundingClientRect().x }] : []; })
      .sort((a, b) => a.x - b.x).map((e) => e.name));
    expect(order.filter((name) => name !== 'full screen')).toEqual(['stream', 'state', 'boxes', 'performance', 'timeline']);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    expect(params(page)).toBe('');
    await context.close();
  });

  test('the Mac app’s bar is over the picture, in its order, and spans the window with the events shown', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`);
    const bar = page.locator('[data-camera-bar]');
    await page.mouse.move(700, 450);
    const order = () => page.evaluate(() => [...document.querySelectorAll('[data-camera-bar] :is(a, button)')]
      .map((e) => ({ name: e.getAttribute('aria-label') ?? e.textContent!.trim(), x: e.getBoundingClientRect().x }))
      .sort((a, b) => a.x - b.x).map((e) => e.name.replace(/( ·)?\s*\d+$/, '')));
    expect(await order()).toEqual(['Spywake', 'Camera settings', 'Cameras', 'Events', 'Boxes', 'Performance figures', 'Full screen', 'Timeline', 'Events']);
    await expect(bar.getByRole('link', { name: 'Cameras' })).toHaveAttribute('aria-current', 'true');
    // The stream and the state beside the tools, in the middle of their height; under the bar back and the name alone.
    const row = await page.evaluate(() => ['[data-stream-chip]', '[data-state-chip]', '.bar-group'].map((s) => {
      const box = document.querySelector(`[data-camera-bar] ${s}`)!.getBoundingClientRect();
      return { x: box.x, middle: (box.top + box.bottom) / 2 };
    }));
    expect(row.map(({ x }) => x)).toEqual(row.map(({ x }) => x).sort((a, b) => a - b));
    for (const { middle } of row) expect(middle).toBeCloseTo(row[0].middle, 0);
    await expect(page.locator('.overlay .chip')).toHaveCount(0);
    // The events button stays where it is as it is pressed.
    const at = await eventsButton(page).boundingBox();
    await eventsButton(page).click();
    await expect(events(page)).toBeVisible();
    expect(await eventsButton(page).boundingBox()).toEqual(at);
    await bar.getByRole('link', { name: 'Cameras' }).click();
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await context.close();
  });

  test('after four seconds the bar and every button over the picture fade together, and the zoom chip stays', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`, undefined, false, 700);
    await page.keyboard.press('ControlOrMeta+ArrowUp');
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
    const shown = () => page.evaluate(() => ['[data-camera-bar]', '.overlay', '[data-zoom-reset]']
      .map((s) => Number(getComputedStyle(document.querySelector(`[data-camera-screen] ${s}`)!).opacity)));
    await expect.poll(shown).toEqual([0, 0, 1]);
    // Nothing faded takes a press or the focus.
    expect(await page.evaluate(() => [...document.querySelectorAll('[data-camera-bar] :is(a, button), .overlay :is(a, button)')].every((e) => (e as HTMLElement).tabIndex === -1))).toBe(true);
    await page.mouse.move(600, 500);
    await page.mouse.move(620, 510);
    await expect.poll(shown).toEqual([1, 1, 1]);
    // They stay while the events are shown.
    await page.keyboard.press('v');
    await page.waitForTimeout(1_500);
    expect(await shown()).toEqual([1, 1, 1]);
    await context.close();
  });

  test('the performance figures: a button and I, at the bottom right of the live picture, one switch with the grid, and nothing while off', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`, undefined, false, 700);
    const figures = page.locator('[data-camera-readout]');
    const button = page.locator('[data-performance-button]');
    await expect(figures).toHaveCount(0);
    await page.keyboard.press('i');
    await expect(figures).toBeVisible();
    await expect(button).toHaveAttribute('aria-pressed', 'true');
    await expect(figures).toContainText(/3840 × 2160 · Main · H\.264/);
    await expect(figures).toContainText(/\d+ fps · [\d.<]+ Mbit\/s/, { timeout: 10_000 });
    await expect(figures).toContainText(/(\d+|<1)% late · \d+ dropped/);
    const place = await page.evaluate(() => {
      const r = document.querySelector('[data-camera-readout]')!.getBoundingClientRect();
      const s = document.querySelector('.stage')!.getBoundingClientRect();
      return { right: s.right - r.right, bottom: s.bottom - r.bottom };
    });
    expect(place).toEqual({ right: 8, bottom: 8 });
    // It does not fade with the buttons.
    await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
    await expect(figures).toBeVisible();
    // Away from live there are none: they are the live picture's.
    await page.keyboard.press('r');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(figures).toHaveCount(0);
    await page.keyboard.press('g');
    await expect(figures).toBeVisible();
    // The same switch as the grid's, kept on this device.
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('1');
    await page.mouse.move(700, 450);
    await button.click();
    await expect(figures).toHaveCount(0);
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('0');
    await context.close();
  });

  test('Full screen has a button that says what it does, and takes the timeline and the events down as it goes in', async ({ browser, browserName }) => {
    test.skip(browserName === 'webkit', 'headless WebKit has no full screen');
    const { context, page } = await open(browser, `/camera/${id}?panel=1&events=1`);
    await page.getByRole('button', { name: 'Full screen', exact: true }).click();
    await expect.poll(() => page.evaluate(() => document.fullscreenElement !== null)).toBe(true);
    await expect.poll(() => params(page)).toBe('');
    await page.mouse.move(700, 450);
    await page.getByRole('button', { name: 'Exit full screen' }).click();
    await expect.poll(() => page.evaluate(() => document.fullscreenElement !== null)).toBe(false);
    await expect(page.getByRole('button', { name: 'Full screen', exact: true })).toBeVisible();
    await context.close();
  });

  test('the camera list has a heading and a tick on the current camera, and no ring: a focused row looks like a hovered one', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`);
    await page.locator('[data-switcher-button]').click();
    const list = page.locator('[data-switcher]');
    await expect(list.getByRole('heading', { name: 'Choose camera' })).toBeVisible();
    const row = (at: number) => page.locator(`[data-switcher-row="${fixture.cameras[at].id}"]`);
    await expect(row(0).locator('[data-switcher-tick]')).toBeVisible();
    await expect(row(1).locator('[data-switcher-tick]')).toHaveCount(0);
    const look = (selector: string) => page.evaluate((s) => {
      const style = getComputedStyle(document.querySelector(s)!);
      return { outline: style.outlineStyle, shadow: style.boxShadow, background: style.backgroundColor };
    }, selector);
    expect(await look('[data-switcher] [role="listbox"]')).toMatchObject({ outline: 'none', shadow: 'none' });
    // The keyboard's highlight, then the pointer's, on the same row: the same look.
    await page.keyboard.press('ArrowDown');
    const byKey = await look(`[data-switcher-row="${fixture.cameras[1].id}"]`);
    await page.keyboard.press('ArrowUp');
    await row(1).hover();
    expect(await look(`[data-switcher-row="${fixture.cameras[1].id}"]`)).toEqual(byKey);
    expect(byKey).toMatchObject({ outline: 'none', shadow: 'none' });
    await context.close();
  });

  test('a button with the keyboard’s focus looks like a hovered one, with no ring', async ({ browser, browserName }) => {
    test.skip(browserName === 'webkit', 'WebKit’s Tab skips buttons and links by default');
    const { context, page } = await open(browser, `/camera/${id}`);
    const look = () => timelineButton(page).evaluate((e) => {
      const style = getComputedStyle(e);
      return { outline: style.outlineStyle, shadow: style.boxShadow, background: style.backgroundColor };
    });
    await timelineButton(page).hover();
    await page.waitForTimeout(400);
    const hovered = await look();
    await page.mouse.move(700, 450);
    for (let i = 0; i < 20 && !(await timelineButton(page).evaluate((e) => e === document.activeElement)); i++) await page.keyboard.press('Tab');
    await page.waitForTimeout(400);
    expect(await look()).toEqual(hovered);
    expect(hovered.outline).toBe('none');
    await context.close();
  });

  // What holds the bar up is what is true on the page, not an event that may never come (review of WEBCAM, 2, 3 and 5).
  test.describe('nothing taken away under the pointer, the focus or an open menu holds the bar up for good', () => {
    const wide = { width: 760, height: 900 }, narrow = { width: 640, height: 900 };
    /** The bar goes with the window's width, and what is left over the picture fades. */
    async function narrowed(page: Page) {
      await page.waitForTimeout(1_000);
      await expect(screen(page), 'held while it is in use').toHaveAttribute('data-overlay', 'shown');
      await page.setViewportSize(narrow);
      await expect(screen(page)).toHaveAttribute('data-bar', 'false');
      // The pointer goes over the picture only now, when the bar it was on is gone and hears nothing.
      await page.mouse.move(300, 700);
      await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden', { timeout: 5_000 });
    }

    test('the pointer on one of its buttons', async ({ browser }) => {
      const { context, page } = await open(browser, `/camera/${id}`, wide, false, 700);
      await page.locator('[data-camera-bar]').getByRole('link', { name: 'Spywake' }).hover();
      await narrowed(page);
      await context.close();
    });

    test('the keyboard’s focus on one of its links', async ({ browser, browserName }) => {
      const { context, page } = await open(browser, `/camera/${id}`, wide, false, 700);
      await page.keyboard.press(browserName === 'webkit' ? 'Alt+Tab' : 'Tab');
      await expect(page.locator('[data-camera-bar]').getByRole('link', { name: 'Spywake' })).toBeFocused();
      await narrowed(page);
      await context.close();
    });

    test('the keyboard’s focus on a button the row has no more room for', async ({ browser }) => {
      const { context, page } = await open(browser, `/camera/${id}`, { width: 740, height: 450 }, false, 700);
      const button = page.locator('.overlay [data-performance-button]');
      await page.keyboard.press('Shift');
      await button.focus();
      expect(await button.evaluate((e) => e.matches(':focus-visible'))).toBe(true);
      await page.waitForTimeout(1_000);
      await expect(screen(page)).toHaveAttribute('data-overlay', 'shown');
      await page.setViewportSize({ width: 420, height: 320 });
      await expect(button).toBeHidden();
      await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden', { timeout: 5_000 });
      await context.close();
    });

    test('its Boxes menu open', async ({ browser }) => {
      const { context, page } = await open(browser, `/camera/${id}`, wide, false, 700);
      await page.locator('[data-camera-bar] [data-boxes-button]').click();
      await expect(page.locator('[data-boxes-menu]')).toBeVisible();
      await page.mouse.move(300, 700);
      await narrowed(page);
      await context.close();
    });

    test('the camera list, closed after the last other camera went away: the focus goes to the screen', async ({ browser }) => {
      const { context, page } = await open(browser, `/camera/${id}`, undefined, false, 700);
      await page.keyboard.press('c');
      await expect(page.locator('[data-switcher-row]')).toHaveCount(2);
      try {
        await fixture.setCameraState(fixture.cameras[1].id, 'disabled');
        await expect(page.locator('[data-switcher-row]')).toHaveCount(1, { timeout: 10_000 });
        await page.keyboard.press('Escape');
        await expect(page.locator('[data-switcher-button]')).toHaveCount(0);
        await expect(page.locator('main[data-screen]')).toBeFocused();
        await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden', { timeout: 5_000 });
      } finally {
        await fixture.setCameraState(fixture.cameras[1].id, 'active');
      }
      await context.close();
    });

    test('a button pressed with the mouse gives the focus back as it fades: Space pauses, and presses nothing unseen', async ({ browser }) => {
      const { context, page } = await open(browser, `/camera/${id}`, undefined, false, 700);
      await page.mouse.move(700, 450);
      await page.locator('[data-performance-button]').click();
      const figures = page.locator('[data-camera-readout]');
      await expect(figures).toBeVisible();
      await page.mouse.move(700, 450);
      await expect(screen(page)).toHaveAttribute('data-overlay', 'hidden');
      await page.keyboard.press(' ');
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
      expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).toBe('1');
      await context.close();
    });
  });

  test('a row short of room gives up Performance figures first, then Full screen, and keeps the name and the state in the window', async ({ browser }) => {
    const was = fixture.cameras[0].name;
    await fixture.rename(0, 'Front garden, gate and drive');
    try {
      const { context, page } = await open(browser, `/camera/${id}?panel=1`, { width: 844, height: 390 }, true);
      const at = async (width: number, height: number) => {
        await page.setViewportSize({ width, height });
        await expect.poll(() => page.evaluate(() => innerWidth)).toBe(width);
        await page.waitForTimeout(300);
        return page.evaluate(() => {
          const row = document.querySelector<HTMLElement>('.overlay')!;
          const shown = (s: string) => (row.querySelector(s)?.getClientRects().length ?? 0) > 0;
          const name = row.querySelector<HTMLElement>('#camera-name .label')!;
          return {
            inside: [...row.querySelectorAll('a, button, .chip')].every((e) => { const r = e.getBoundingClientRect(); return r.width === 0 || (r.left >= 0 && r.right <= innerWidth); }),
            readable: name.scrollWidth <= name.clientWidth + 1 || name.clientWidth >= 88,
            performance: shown('[data-performance-button]'), fullScreen: shown('[data-full-screen-button]'), timeline: shown('[data-timeline-button]'), state: shown('[data-state-chip]'),
          };
        });
      };
      const canFullScreen = await page.evaluate(() => document.fullscreenEnabled);
      for (const recorded of [false, true]) {
        if (recorded) {
          await page.keyboard.press('r');
          await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
        }
        const seen = [];
        for (const [width, height] of [[844, 390], [740, 450], [700, 450], [640, 360], [568, 320]] as const) {
          const row = await at(width, height);
          expect({ width, recorded, ...row }).toMatchObject({ width, recorded, inside: true, readable: true, timeline: true, state: true });
          // Never Full screen before Performance figures.
          if (row.performance && canFullScreen) expect(row.fullScreen, `${width} px`).toBe(true);
          seen.push(row.performance);
        }
        expect(seen[0], 'room for all at 844 px').toBe(true);
        expect(seen.at(-1), 'none for the figures at 568 px').toBe(false);
      }
      await context.close();
    } finally {
      await fixture.rename(0, was);
    }
  });

  for (const touch of [false, true]) {
    test(`the bar and the row under it fit every window from 700 to 1000 px, with and without the events, at 100% and 200% text, for ${touch ? 'a finger' : 'a pointer'}`, async ({ browser }) => {
      test.setTimeout(240_000);
      const was = fixture.cameras[0].name;
      await fixture.rename(0, 'Front garden and gate');
      const { context, page } = await open(browser, `/camera/${id}`, { width: 1000, height: 600 }, touch);
      try {
        await page.keyboard.press('r');
        await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-timeline', 'recorded');
        const bad: string[] = [];
        const given = new Set<string>();
        for (const text of [1, 2]) for (const events of [false, true]) {
          await page.setViewportSize({ width: 1000, height: 600 });
          if ((await page.locator('[data-events-button]').getAttribute('aria-label') === 'Hide events') !== events) await page.keyboard.press('v');
          // The longest words there are, in nodes of their own: the page goes on writing the time into its own.
          await page.evaluate((text) => {
            for (const [name, px] of Object.entries({ micro: 10.5, chip: 11, caption: 12, small: 13, body: 15, title: 17 })) document.documentElement.style.setProperty(`--sw-size-${name}`, `${px * text}px`);
            document.querySelector('[data-state-chip] .words')!.replaceChildren('Wed 30 Dec 10:39:12\u00a0PM');
            document.querySelector('[data-camera-bar-events] .count')!.replaceChildren(' · 1288');
          }, text);
          for (let width = 1000; width >= 700; width -= 4) {
            await page.setViewportSize({ width, height: 600 });
            const found = await page.evaluate(async (width) => {
              while (innerWidth !== width) await new Promise(requestAnimationFrame);
              for (let i = 0; i < 4; i++) await new Promise(requestAnimationFrame);
              const bar = document.querySelector<HTMLElement>('[data-camera-bar]')!, row = document.querySelector<HTMLElement>('.overlay')!;
              const stage = document.querySelector('.stage')!.getBoundingClientRect(), barBox = bar.getBoundingClientRect();
              const boxes = (root: HTMLElement, all: string) => [...root.querySelectorAll<HTMLElement>(all)]
                .map((e) => ({ name: e.getAttribute('aria-label') ?? e.textContent!.trim().slice(0, 20), box: e.getBoundingClientRect() })).filter(({ box }) => box.width > 0);
              const inBar = boxes(bar, 'a, button'), inRow = boxes(row, '.back, #camera-name :is(button, .plain), .chip, [data-stream-chip]');
              const has = (s: string) => (document.querySelector(s)?.getClientRects().length ?? 0) > 0;
              const over = (a: DOMRect, b: DOMRect) => Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5;
              const all = [...inBar, ...inRow];
              const name = row.querySelector<HTMLElement>('#camera-name :is(.label, .plain)')!, state = row.querySelector<HTMLElement>('[data-state-chip]')!;
              return {
                bad: [
                  ...inBar.filter(({ box }) => box.left < 0 || box.right > innerWidth || box.bottom > barBox.bottom + 0.5 || box.top < 0).map(({ name }) => `${name} runs off the bar`),
                  ...inRow.filter(({ box }) => box.left < stage.left || box.right > stage.right + 0.5).map(({ name }) => `${name} runs off the picture`),
                  ...all.flatMap((a, i) => all.slice(i + 1).filter((b) => over(a.box, b.box)).map((b) => `${a.name} over ${b.name}`)),
                  ...['[data-camera-bar] .tab[aria-current]', '[data-camera-bar-events]', '[data-timeline-button]', '[data-events-button]', '[data-boxes-button]', '[data-state-chip]'].filter((s) => !has(s)).map((s) => `${s} is gone`),
                  ...(name.scrollWidth > name.clientWidth + 1 ? ['the name is cut'] : []),
                  ...(inRow.some(({ box }) => box.bottom > parseFloat(getComputedStyle(row).getPropertyValue('--camera-row-bottom')) + 0.5) ? ['the row goes past its end'] : []),
                  ...(inRow.some(({ box }) => box.top < barBox.bottom) ? ['the row runs into the bar'] : []),
                  ...(state.scrollWidth > state.clientWidth + 1 ? ['the state is cut'] : []),
                  ...(!has('[data-performance-button]') && has('.brand > span') ? ['a tool went before the word Spywake'] : []),
                ],
                given: `${bar.dataset.fit} | ${row.dataset.fit}`,
              };
            }, width);
            given.add(found.given);
            if (found.bad.length) bad.push(`${width}, text ${text}, events ${events}: ${found.bad.join(', ')}`);
          }
        }
        expect(bad).toEqual([]);
        // The sweep was tight enough to need every step of the row's, and the bar's first.
        expect([...given].some((steps) => steps.includes('brand'))).toBe(true);
        expect([...given].some((steps) => steps.endsWith('lines'))).toBe(true);
      } finally {
        await context.close();
        await fixture.rename(0, was);
      }
    });
  }

  test('as the bar goes, the focus of its open Boxes menu goes to the button in the row, and an open camera list stays under the name', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`, { width: 760, height: 520 });
    await page.locator('[data-camera-bar] [data-boxes-button]').click();
    await expect(page.locator('[data-boxes-menu]')).toBeVisible();
    await page.setViewportSize({ width: 760, height: 480 });
    await expect(screen(page)).toHaveAttribute('data-bar', 'false');
    await expect(page.locator('[data-boxes-menu]')).toHaveCount(0);
    await expect(page.locator('.overlay [data-boxes-button]')).toBeFocused();

    const under = async () => {
      const [list, name] = await Promise.all(['[data-switcher]', '[data-switcher-button]'].map(async (each) => (await page.locator(each).boundingBox())!));
      return Math.round(list.y - name.y - name.height);
    };
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('c');
    expect(await under()).toBe(6);
    await page.setViewportSize({ width: 760, height: 520 });
    await expect(screen(page)).toHaveAttribute('data-bar', 'true');
    await expect.poll(under).toBe(6);
    await context.close();
  });

  test('a camera opens on the stream its whole picture needs, and a change between Fill and Whole tells the worker each thing once', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 640, height: 450 } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const page = await context.newPage();
    // Its sub stream squeezed to 640 × 480: as large as the 640 × 450 canvas, and smaller than the 800 × 450 picture it is cut from.
    const squeezed = <T>(message: T): T => JSON.parse(JSON.stringify(message), (_, value: unknown) => {
      const resource = value as { kind?: string; data?: { streams?: { sub?: { probe?: { width?: number; height?: number } } } } } | null;
      if (resource?.kind === 'health' && resource.data?.streams?.sub?.probe?.width) Object.assign(resource.data.streams.sub.probe, { width: 640, height: 480 });
      return value;
    }) as T;
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, json: squeezed(await response.json() as unknown) });
    });
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      ws.connectToServer().onMessage((message) => ws.send(typeof message === 'string' ? JSON.stringify(squeezed(JSON.parse(message))) : message));
    });
    await page.addInitScript(() => {
      const told: { type: string; size?: unknown }[] = [];
      (window as unknown as { told: typeof told }).told = told;
      const post = Worker.prototype.postMessage;
      Worker.prototype.postMessage = function (this: Worker, message: { type: string }, ...rest: unknown[]) {
        told.push(message);
        return (post as (...all: unknown[]) => void).call(this, message, ...rest);
      } as typeof post;
    });
    const asked: string[] = [];
    page.on('websocket', (socket) => {
      if (!socket.url().includes('/v0/media')) return;
      const record = (value: unknown) => {
        for (const lane of (value as { lanes?: { stream: string; source: { kind: string } }[] }).lanes ?? []) if (lane.source.kind === 'live') asked.push(lane.stream);
      };
      const initial = new URL(socket.url()).searchParams.get('initial');
      if (initial) record(JSON.parse(initial));
      socket.on('framesent', ({ payload }) => {
        if (typeof payload === 'string' && (JSON.parse(payload) as { type?: string }).type === 'subscribe') record(JSON.parse(payload));
      });
    });
    await page.goto(`${fixture.origin}/camera/${id}`);
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
    expect(asked.length).toBeGreaterThan(0);
    expect(new Set(asked), asked.join()).toEqual(new Set(['main']));

    await page.waitForTimeout(500);
    type Told = { type: string; place?: { picture: { width: number; height: number }; marks?: boolean } };
    const told = () => page.evaluate(() => (window as unknown as { told: Told[] }).told.splice(0).map(({ type, place }) => ({ type, place })));
    await told();
    await page.keyboard.press('w');
    await page.waitForTimeout(600);
    const during = await told();
    // The crop, the canvas and the size the stream is chosen by come as one, each step of the move once.
    expect(during.filter(({ type }) => ['view', 'resize'].includes(type))).toEqual([]);
    const places = during.filter(({ type }) => type === 'place').map(({ place }) => place!);
    expect(places.length).toBeGreaterThan(0);
    expect(new Set(places.map((place) => JSON.stringify(place))).size, 'none told twice').toBe(places.length);
    // The whole picture's size is the one the move ends at from its first step on, so the stream is chosen once.
    expect(new Set(places.map(({ picture }) => `${picture.width} × ${picture.height}`))).toEqual(new Set(['640 × 360']));
    expect(places.at(-1)!.marks, 'Whole cuts nothing off').toBe(false);
    await context.close();
  });

  test('away from live the performance figures are off the table: their button is greyed out and I does nothing', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`);
    const button = page.locator('[data-performance-button]');
    await expect(button).toBeEnabled();
    await page.keyboard.press('r');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(button).toBeDisabled();
    await page.keyboard.press('i');
    await page.waitForTimeout(200);
    await expect(button).toHaveAttribute('aria-pressed', 'false');
    expect(await page.evaluate(() => localStorage.getItem('sw.grid.readout'))).not.toBe('1');
    await page.keyboard.press('g');
    await expect(button).toBeEnabled();
    await page.keyboard.press('i');
    await expect(button).toHaveAttribute('aria-pressed', 'true');
    await context.close();
  });

  test('the Events player has no Full screen button: the page around it would go full screen, not the picture', async ({ browser }) => {
    const { context, page } = await open(browser, `/events?ev=${event.id}`, undefined, false, undefined, false);
    const player = page.locator('[data-events-player] [data-camera-screen]');
    await expect(player.locator('.overlay [data-boxes-button]')).toBeVisible({ timeout: 20_000 });
    await expect(player.locator('[data-full-screen-button]')).toHaveCount(0);
    await context.close();
  });

  test('today’s count is the top bar’s own: opening a camera asks for it no second time, and the tab’s name says it', async ({ browser }) => {
    const { context, page } = await open(browser, '/', undefined, false, undefined, false);
    let asked = 0;
    page.on('request', (request) => { if (request.url().includes('/activity/days')) asked++; });
    await expect(page.locator('[data-events-today]').first()).toHaveText(/^\d+$/);
    const before = asked;
    await page.locator(`a.tile[data-camera="${id}"]`).click();
    const tab = page.locator('[data-camera-bar-events]');
    await expect(tab).toHaveAccessibleName(/^Events · \d+$/);
    await page.waitForTimeout(1_000);
    expect(asked).toBe(before);
    await context.close();
  });

  test('an event opened from an earlier day with both panels down is in the list once its events come up', async ({ browser }) => {
    const { context, page } = await open(browser, `/camera/${id}`);
    const HOUR = 3_600 * S;
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const made = (startUs: number): IncidentItem => {
      const by = startUs - event.start_us;
      return { ...event, id: randomUUID(), start_us: startUs, end_us: event.end_us! + by, activity_end_us: event.activity_end_us + by };
    };
    // Enough in the last day to fill the column, so it asks for no more on its own; and one from six days ago.
    const old = made(now - 6 * 24 * HOUR);
    const all = [...Array.from({ length: 40 }, (_, i) => made(now - HOUR / 2 - (i * HOUR) / 2)), old];
    await page.route('**/v0/incidents?*', async (route) => {
      const query = new URL(route.request().url()).searchParams;
      const from = Number(query.get('start_us') ?? 0), to = Number(query.get('end_us') ?? Number.MAX_SAFE_INTEGER);
      // The step back from live has no start: it finds the old one alone.
      const items = query.has('start_us') ? all.filter((item) => item.start_us >= from && item.start_us < to) : [old];
      await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items, next_cursor: null }) });
    });
    await page.keyboard.press('[');
    await expect(screen(page)).toHaveAttribute('data-selected-event', old.id);
    await page.keyboard.press('v');
    await expect(events(page).locator('[data-event-row]').first()).toBeVisible();
    await expect(events(page).locator(`[data-event-row="${old.id}"]`)).toHaveCount(1, { timeout: 10_000 });
    await context.close();
  });

  test('with no other camera the name is plain text, and C does nothing', async ({ browser }) => {
    const other = `/cameras/${fixture.cameras[1].id}`;
    const current = await fixture.api<Item_for_Camera>('GET', other);
    await fixture.api('PUT', other, { ...current.value.value, enabled: false, state: 'disabled' }, { 'If-Match': current.etag ?? '' });
    const { context, page } = await open(browser, `/camera/${id}`);
    await expect(page.locator('#camera-name')).toHaveText(fixture.cameras[0].name);
    await expect(page.locator('[data-switcher-button]')).toHaveCount(0);
    await page.keyboard.press('c');
    await page.waitForTimeout(300);
    await expect(page.locator('[data-switcher]')).toHaveCount(0);
    await context.close();
    // On an upright phone its pill is drawn as high as Back and the Timeline button beside it: 32 px, 8 from the top.
    const phone = await open(browser, `/camera/${id}`, { width: 390, height: 844 }, true);
    const pill = (await phone.page.locator('#camera-name .plain').boundingBox())!;
    expect({ y: pill.y, height: pill.height }).toEqual({ y: 8, height: 32 });
    await phone.context.close();
  });
});
