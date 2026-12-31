import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The grid's tools, as the Mac app has them (WEBTOP): the top bar's order, the Boxes menu with the grid's picture
// setting, B and W, the totals beside Live, a tile's right-click menu, and a focused control looking like a hovered
// one. Every context goes through useLoopbackApp before its first page, so nothing outside 127.0.0.1 is contacted.
// Nothing here saves or opens a picture of a tile: a snapshot is checked by its name and its size alone.

const TOOLS = ['data-grid-boxes', 'data-performance-toggle', 'data-full-screen-toggle', 'data-overview-toggle', 'data-arrange-toggle', 'data-grid-visibility'] as const;

/** The top bar's settings and tools shown now, left to right, by their test attribute. */
const shownTools = (page: Page) => page.evaluate((names) => {
  const found = [...document.querySelectorAll<HTMLElement>('header.topbar button, header.topbar a.settings-link')]
    .filter((element) => element.getClientRects().length > 0)
    .map((element) => ({
      name: [...names, 'data-grid-options'].find((name) => element.hasAttribute(name)) ?? element.getAttribute('aria-label') ?? '',
      x: element.getBoundingClientRect().x,
    }));
  return found.sort((a, b) => a.x - b.x).map((tool) => tool.name);
}, TOOLS);

/** Anything in the top bar that runs past a window `width` px wide or over its neighbour, in px. */
const barOverrun = (page: Page, width: number) => page.evaluate((width) => {
  const bar = document.querySelector<HTMLElement>('header.topbar')!;
  const parts = [...bar.querySelectorAll<HTMLElement>('.brand, .settings-link, .tab, .bar-tool, .grid-live, .grid-totals, .grid-state time span:last-child, .link-pill')]
    .map((element) => ({ name: element.className.replace(/ ?svelte-\S+/, '') || element.tagName, box: element.getBoundingClientRect() }))
    .filter(({ box }) => box.width > 0).sort((a, b) => a.box.left - b.box.left);
  const problems = parts.filter(({ box }) => box.right > width + 0.5).map(({ name, box }) => `${name} past the window by ${Math.round(box.right - width)}`);
  // Nor do a control's words run out of it.
  for (const tab of bar.querySelectorAll<HTMLElement>('.tab, .bar-tool, .brand')) if (tab.scrollWidth > tab.clientWidth + 1) problems.push(`${tab.textContent!.trim()} out of its button by ${tab.scrollWidth - tab.clientWidth}`);
  for (let i = 1; i < parts.length; i++) {
    const over = parts[i - 1].box.right - parts[i].box.left;
    if (over > 0.5) problems.push(`${parts[i - 1].name} over ${parts[i].name} by ${Math.round(over)}`);
  }
  return problems;
}, width);

/** Lets a test close the page's event socket and refuse new ones: Reconnecting…, as `/info` still answers. Before the first page. */
async function cuttable(page: Page) {
  let cut = false;
  const sockets: WebSocketRoute[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    if (cut) return void ws.close({ code: 1011, reason: 'Test: refused' });
    ws.connectToServer();
    sockets.push(ws);
  });
  return async () => {
    cut = true;
    for (const ws of sockets) await ws.close({ code: 1011, reason: 'Test: dropped' });
    await expect(page.locator('[data-link-pill="reconnecting"]')).toHaveCount(1, { timeout: 20_000 });
  };
}

test.describe('the grid’s tools', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let installation: string;
  let ids: string[];

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    installation = (await fixture.api<Info>('GET', '/info')).value.id;
    ids = fixture.cameras.map((camera) => camera.id);
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(context: BrowserContext, page: Page, { cookie = admin, path = '/', width = 1440, height = 900 } = {}) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize({ width, height });
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()); });
    await page.goto(fixture.origin + path);
    await expect(page.locator('a.tile')).toHaveCount(4);
    if (!path.includes('t=')) await expect(page.locator('a.tile .frame.pictured')).toHaveCount(4, { timeout: 30_000 });
    return errors;
  }
  /** This browser's stored picture setting for the grid; Fill when nothing is stored. */
  const storedPictures = (page: Page) => page.evaluate((prefix) => {
    const key = Object.keys(localStorage).find((name) => name.startsWith(prefix));
    return key ? (JSON.parse(localStorage.getItem(key)!) as { pictures?: string }).pictures ?? 'fill' : 'fill';
  }, `sw.grid.${installation}.`);
  const tile = (page: Page, index: number) => page.locator(`a.tile[data-camera="${ids[index]}"]`);
  const tileMenu = (page: Page) => page.locator('[data-tile-menu]');
  const box = (page: Page, index: number) => tile(page, index).boundingBox();

  test('stand in the top bar in the Mac app’s order, on the grid only, and give way while it is arranged', async ({ context, page }) => {
    const errors = await open(context, page);
    expect(await shownTools(page)).toEqual(['Settings', ...TOOLS]);
    for (const [name, label, key] of [
      ['data-grid-boxes', 'Boxes', 'B W'], ['data-performance-toggle', 'Performance figures', 'I'], ['data-full-screen-toggle', 'Full screen', 'F'],
      ['data-overview-toggle', 'Show all-cameras timeline', 'T'], ['data-arrange-toggle', 'Arrange', 'A'], ['data-grid-visibility', 'Camera visibility', null],
    ] as const) {
      await expect(page.locator(`[${name}]`), name).toHaveAccessibleName(label);
      if (key) await expect(page.locator(`[${name}]`), name).toHaveAttribute('aria-keyshortcuts', key);
    }
    // Nothing is drawn over the pictures but each tile's own marks.
    await page.mouse.move(720, 500);
    await expect(page.locator('.readout-dock, .readout-bar')).toHaveCount(0);
    await expect(page.locator('[data-grid-area] button')).toHaveCount(0);

    await page.keyboard.press('a');
    await expect(page.locator('[data-arrange-bar]')).toBeVisible();
    expect(await shownTools(page)).toEqual(['Settings', 'data-overview-toggle', 'data-arrange-toggle']);
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-grid-boxes]')).toBeVisible();

    await page.locator('header.topbar a.settings-link').click();
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
    expect(await shownTools(page)).toEqual(['Settings']);
    expect(errors).toEqual([]);
  });

  test('the Boxes menu has the grid’s own Fill or Whole, which W and Arrange change too; B turns the boxes off', async ({ context, page }) => {
    const errors = await open(context, page);
    const button = page.locator('[data-grid-boxes]');
    const menu = page.locator('[data-boxes-menu]');
    const fit = (value: string) => menu.locator(`[data-boxes-setting="gridFit"][value="${value}"]`);
    const grid = page.locator('[data-grid]');
    const filled = await grid.boundingBox();
    await button.click();
    await expect(menu).toBeVisible();
    await expect(button).toHaveAttribute('aria-expanded', 'true');
    await expect(menu.locator('legend').nth(1)).toHaveText(/^Picture\s*W$/);
    await expect(fit('fill')).toBeChecked();
    // Under its button, inside the window.
    const [under, at] = [(await menu.boundingBox())!, (await button.boundingBox())!];
    expect(under.y).toBeGreaterThanOrEqual(at.y + at.height);
    expect(under.x + under.width).toBeLessThanOrEqual(1440);
    await page.setViewportSize({ width: 1600, height: 700 });
    await fit('whole').check();
    await expect.poll(() => storedPictures(page)).toBe('whole');
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(button).toBeFocused();
    const whole = (await grid.boundingBox())!.width;
    // A camera's own picture setting is another one.
    expect(await page.evaluate(() => localStorage.getItem('sw.device.cameraFit'))).toBeNull();

    // The same setting in Arrange's bar.
    await page.keyboard.press('a');
    await expect(page.locator('[data-arrange-bar] [data-pictures="whole"]')).toHaveAttribute('aria-pressed', 'true');
    await page.keyboard.press('Escape');
    // W, back to Fill: the grid is wider at once in this wide, low window.
    await page.keyboard.press('w');
    await expect.poll(() => storedPictures(page)).toBe('fill');
    await expect.poll(async () => (await grid.boundingBox())!.width).toBeGreaterThan(whole + 100);
    await page.setViewportSize({ width: 1440, height: 900 });
    await expect.poll(async () => (await grid.boundingBox())!.width).toBe(filled!.width);

    await page.keyboard.press('b');
    await expect(button).toHaveAccessibleName('Boxes off');
    expect(await page.evaluate(() => localStorage.getItem('sw.device.boxes'))).toBe('false');
    await page.keyboard.press('b');
    await expect(button).toHaveAccessibleName('Boxes');
    expect(errors).toEqual([]);
  });

  test('Settings → This device has a row for the grid’s pictures and one for a camera’s', async ({ context, page }) => {
    const errors = await open(context, page);
    await page.keyboard.press('w');
    await expect.poll(() => storedPictures(page)).toBe('whole');
    await page.locator('header.topbar a.settings-link').click();
    await page.locator('[data-settings-link="device"]').click();
    const row = (name: string) => page.locator(`[data-setting="${name}"]`);
    for (const [setting, name] of [['gridPictures', 'Grid picture'], ['cameraFit', 'Camera picture']]) {
      await expect(row(setting).and(page.getByRole('radiogroup', { name, exact: true }))).toHaveCount(1);
      await expect(row(setting).locator('label')).toHaveText(['Fill', 'Whole']);
    }
    await expect(page.getByRole('switch', { name: 'Performance figures', exact: true })).toHaveCount(1);
    await expect(row('gridPictures').getByRole('radio', { name: 'Whole' })).toBeChecked();
    await expect(row('cameraFit').getByRole('radio', { name: 'Fill' })).toBeChecked();
    await row('gridPictures').getByRole('radio', { name: 'Fill' }).check();
    await row('cameraFit').getByRole('radio', { name: 'Whole' }).check();
    await expect.poll(() => storedPictures(page)).toBe('fill');
    expect(await page.evaluate(() => localStorage.getItem('sw.device.cameraFit'))).toBe('"whole"');
    // The keyboard's focus is no ring here either.
    await page.keyboard.press('ArrowLeft');
    await expect(row('cameraFit').getByRole('radio', { name: 'Fill' })).toBeFocused();
    expect(await row('cameraFit').locator('.nf-seg-option').first().evaluate((element) => getComputedStyle(element).outlineStyle)).toBe('none');
    await page.goBack();
    expect(errors).toEqual([]);
  });

  test('the totals stand beside Live, from the button or I, and never move the tabs', async ({ context, page }) => {
    const errors = await open(context, page);
    const button = page.locator('[data-performance-toggle]');
    const events = page.locator('header.topbar [data-events-tab]');
    const before = (await events.boundingBox())!.x;
    await button.click();
    await expect(button).toHaveAttribute('aria-pressed', 'true');
    const totals = page.locator('header.topbar [data-readout-totals]');
    await expect(totals).toHaveText(/^4 playing · \d+ fps · \d+(\.\d)? Mbit\/s$/, { timeout: 10_000 });
    const [live, line] = [(await page.locator('.grid-live').boundingBox())!, (await totals.boundingBox())!];
    expect(line.x).toBeGreaterThanOrEqual(live.x + live.width);
    expect(line.x - live.x - live.width).toBeLessThan(24);
    expect((await events.boundingBox())!.x).toBe(before);
    // Arranging or a recorded time has no live figures.
    await page.keyboard.press('a');
    await expect(totals).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(totals).toHaveCount(1);
    await page.keyboard.press('i');
    await expect(totals).toHaveCount(0);
    await expect(button).toHaveAttribute('aria-pressed', 'false');
    expect(errors).toEqual([]);
  });

  for (const touch of [false, true]) {
    test(`nothing in the bar meets or leaves the window at any width with ${touch ? 'touch' : 'a mouse'}: live with the totals, at a recorded time, and either while Reconnecting…`, async ({ browser }) => {
      test.setTimeout(150_000);
      const at = (await fixture.api<Info>('GET', '/info')).value.now_us - 2_000_000;
      for (const path of ['/', `/?t=${at}`]) {
        const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: touch, isMobile: touch });
        const page = await context.newPage();
        await page.addInitScript(() => localStorage.setItem('sw.grid.readout', '1'));
        const cut = await cuttable(page);
        await open(context, page, { path });
        // Real touch targets: 44 px, by the pointer the page is told of.
        expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(touch);
        if (path === '/') await expect(page.locator('[data-readout-totals]')).toHaveText(/\d+ fps/, { timeout: 10_000 });
        const has = await page.evaluate(() => document.fullscreenEnabled) ? TOOLS : TOOLS.filter((tool) => tool !== 'data-full-screen-toggle');
        // A busy day's count.
        await page.locator('header.topbar [data-events-today]').evaluate((count) => { count.firstChild!.nodeValue = '1284'; });
        for (const link of ['there', 'reconnecting'] as const) {
          if (link === 'reconnecting') await cut();
          // The longest time of day, as a server on the 12-hour clock has it.
          if (path !== '/') await page.locator('.grid-state time span').last().evaluate((time) => { time.firstChild!.nodeValue = '11:14:05 PM'; });
          for (const [width, height] of [[320, 640], [360, 780], [390, 844], [599, 900], [600, 900], [600, 400], [667, 375], [699, 900], [768, 1024], [800, 900], [820, 1180], [844, 390], [860, 900], [932, 430], [1000, 700], [1024, 768], [1180, 820], [1280, 800], [1366, 1024], [1440, 900]]) {
            await page.setViewportSize({ width, height });
            const where = `${width} × ${height}, ${path === '/' ? 'live' : 'recorded'}, link ${link}`;
            // Whatever gave way, the way to every tool stays; and with room, nothing gives way that needn't.
            const kept = link !== 'there' || width < 390 ? [] : width < 1024 ? ['data-overview-toggle', 'data-arrange-toggle'] : has;
            await expect.poll(async () => {
              const tools = await shownTools(page);
              return [...await barOverrun(page, width), ...kept.filter((tool) => !tools.includes(tool)),
                ...has.filter((tool) => !tools.includes(tool) && !tools.includes('data-grid-options'))];
            }, { message: where, timeout: 2_000 }).toEqual([]);
            if (path !== '/') await expect(page.locator('.grid-state time span').last(), where).toBeVisible();
          }
        }
        await context.close();
      }
    });
  }

  test('in the narrowest bar the timeline and Arrange are in Grid options too, and work from it', async ({ browser }) => {
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us - 2_000_000;
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true });
    const page = await context.newPage();
    const cut = await cuttable(page);
    await open(context, page, { path: `/?t=${at}`, width: 230, height: 640 });
    await cut();
    // A server on the 12-hour clock.
    await page.locator('.grid-state time span').last().evaluate((time) => { time.firstChild!.nodeValue = '11:14:05 PM'; });
    await expect.poll(() => shownTools(page)).toEqual(['data-grid-options']);
    const item = (id: string) => page.locator(`[data-grid-options-menu] [data-menu-item="${id}"]`);
    await page.locator('[data-grid-options]').tap();
    await item('timeline').tap();
    await expect(page.locator('[data-overview]')).toBeVisible();
    await page.locator('[data-grid-options]').tap();
    await item('timeline').tap();
    await expect(page.locator('[data-overview]')).toHaveCount(0);
    await page.locator('[data-grid-options]').tap();
    await item('arrange').tap();
    await expect(page.locator('[data-arrange-bar]')).toBeVisible();
    await expect.poll(() => barOverrun(page, 280)).toEqual([]);
    // Grid options is gone: the focus went to a control that is shown.
    await expect.poll(() => page.evaluate(() => document.activeElement !== document.body && document.activeElement!.getClientRects().length > 0)).toBe(true);
    await context.close();
  });

  test('a menu open under a button of the bar stays under it as the window changes; when the button goes the menu closes, and the focus goes to a control that is shown', async ({ context, page }) => {
    await open(context, page, { width: 1300, height: 800 });
    const focused = () => page.evaluate(() => {
      const element = document.activeElement as HTMLElement;
      return element !== document.body && element.getClientRects().length > 0 && element.closest('header.topbar') !== null;
    });
    for (const [button, menu] of [['data-grid-boxes', 'data-boxes-menu'], ['data-grid-visibility', 'data-visibility-menu']]) {
      await page.setViewportSize({ width: 1300, height: 800 });
      await page.locator(`[${button}]`).click();
      await expect(page.locator(`[${menu}]`)).toBeVisible();
      await page.setViewportSize({ width: 1100, height: 700 });
      await expect.poll(async () => {
        const [under, at] = [(await page.locator(`[${menu}]`).boundingBox())!, (await page.locator(`[${button}]`).boundingBox())!];
        return Math.abs(under.x + under.width - at.x - at.width) < 1 && under.y - at.y - at.height < 12;
      }, { message: `${menu} under its button` }).toBe(true);
      await page.setViewportSize({ width: 330, height: 800 });
      await expect(page.locator(`[${button}]`)).toBeHidden();
      await expect(page.locator(`[${menu}]`)).toHaveCount(0);
      await expect.poll(focused, { message: `${menu}: focus` }).toBe(true);
    }
    // And from Grid options to the wide bar, for the menu itself and for one opened from it.
    for (const item of [null, 'visibility', 'boxes']) {
      await page.setViewportSize({ width: 330, height: 800 });
      await page.locator('[data-grid-options]').click();
      if (item) await page.locator(`[data-menu-item="${item}"]`).click();
      const menus = page.locator('[data-grid-options-menu], [data-visibility-menu], [data-boxes-menu]');
      await expect(menus).toHaveCount(1);
      await page.setViewportSize({ width: 1300, height: 800 });
      await expect(menus, `${item}`).toHaveCount(0);
      await expect.poll(focused, { message: `${item}: focus` }).toBe(true);
    }
  });

  /** Where the open menu has been, frame by frame, since `watchMenu`: one place when it opened and stayed. */
  const watchMenu = (page: Page) => page.evaluate(() => {
    const places: string[] = [];
    (window as Window & { __places?: string[] }).__places = places;
    const look = () => {
      const menu = document.querySelector('[role="menu"]');
      if (menu) {
        const box = menu.getBoundingClientRect();
        const place = [box.x, box.y, box.width].map((value) => Math.round(value * 10) / 10).join(' ');
        if (place !== places.at(-1)) places.push(place);
      }
      requestAnimationFrame(look);
    };
    requestAnimationFrame(look);
  });
  const menuPlaces = (page: Page) => page.evaluate(() => (window as Window & { __places?: string[] }).__places!);

  test('leaving the grid from the Boxes menu leaves nothing of it behind: no focus taken in Settings, and the button at rest on the way back', async ({ context, page }) => {
    await open(context, page);
    const button = page.locator('[data-grid-boxes]');
    await button.click();
    await expect(button).toHaveAttribute('aria-expanded', 'true');
    await page.locator('[data-boxes-menu]').getByRole('link', { name: 'Settings → Viewing' }).click();
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
    const search = page.getByRole('searchbox').or(page.getByPlaceholder('Search settings')).first();
    await search.focus();
    for (const width of [1300, 1100, 1440]) {
      await page.setViewportSize({ width, height: 900 });
      await page.waitForTimeout(150);
      await expect(search).toBeFocused();
    }
    await page.locator('header.topbar nav > a.tab').first().click();
    await expect(page.locator('a.tile')).toHaveCount(4);
    await expect(button).toHaveAttribute('aria-expanded', 'false');
  });

  test('a menu near the right edge opens in its place and stays there; a longer name moves it once, not step by step', async ({ context, page }) => {
    await open(context, page);
    const menu = page.locator('[data-visibility-menu]');
    await watchMenu(page);
    await page.mouse.click(1430, 300, { button: 'right' });
    await expect(tileMenu(page)).toBeVisible();
    await page.waitForTimeout(300);
    expect(await menuPlaces(page)).toHaveLength(1);
    await page.keyboard.press('Escape');
    await page.locator('[data-grid-visibility]').click();
    await expect(menu).toBeVisible();
    await page.waitForTimeout(300);
    expect((await menuPlaces(page)).slice(1)).toHaveLength(1);
    await page.locator('[data-menu-item="hide-cameras"]').click();
    const right = (await menu.boundingBox())!;
    try {
      await fixture.rename(1, 'The long drive past the old barn and the workshop to the lower gate, then the river');
      await expect(menu.getByRole('menuitem', { name: /^The long drive/ })).toHaveCount(1);
      await page.waitForTimeout(500);
      // At most the frame in which it has grown and not yet been drawn, then its place.
      expect((await menuPlaces(page)).slice(2).length).toBeLessThanOrEqual(2);
      const now = (await menu.boundingBox())!;
      expect(now.width).toBeGreaterThan(right.width + 200);
      expect(now.x + now.width).toBeCloseTo(right.x + right.width, 0);
    } finally {
      await fixture.rename(1, 'Camera 2');
    }
  });

  for (const zoom of [1.1, 1.25]) {
    test(`at ${zoom * 100}% zoom a pixel of rounding costs the bar nothing, live or at a recorded time`, async ({ browser }) => {
      const at = (await fixture.api<Info>('GET', '/info')).value.now_us - 2_000_000;
      // A browser's zoom: more device pixels to each CSS pixel, and as many fewer CSS pixels in the window.
      const context = await browser.newContext({ ignoreHTTPSErrors: true, deviceScaleFactor: zoom });
      const page = await context.newPage();
      await page.addInitScript(() => localStorage.setItem('sw.grid.readout', '1'));
      for (const path of ['/', `/?t=${at}`]) {
        await open(context, page, { path });
        for (const window of [2560, 1920, 1728]) {
          for (let nudge = 0; nudge < 8; nudge++) {
            const width = Math.round(window / zoom) + nudge;
            await page.setViewportSize({ width, height: 800 });
            await expect.poll(() => page.locator('header.topbar').evaluate((bar) => [innerWidth, bar.dataset.fit]), { message: `${width} px, ${path}` }).toEqual([width, '']);
          }
        }
      }
      await context.close();
    });
  }

  test('a hidden bar, or one with no width, gives nothing up', async ({ context, page }) => {
    await open(context, page);
    const bar = page.locator('header.topbar');
    await expect(bar).toHaveAttribute('data-fit', '');
    for (const [property, value] of [['width', '0'], ['display', 'none']]) {
      await bar.evaluate((element, [property, value]) => { element.style.cssText = `${property}: ${value}; padding: 0`; }, [property, value]);
      await page.waitForTimeout(150);
      expect(await bar.getAttribute('data-fit'), property).toBe('');
      await bar.evaluate((element) => { element.style.cssText = ''; });
    }
    await page.setViewportSize({ width: 620, height: 800 });
    await expect(bar).not.toHaveAttribute('data-fit', '');
    const fitted = await bar.getAttribute('data-fit');
    await bar.evaluate((element) => { element.style.display = 'none'; });
    await page.waitForTimeout(150);
    expect(await bar.getAttribute('data-fit')).toBe(fitted);
  });

  test('text made larger on its own, as Safari’s Make Text Bigger does, is fitted too', async ({ context, page }) => {
    await open(context, page, { width: 700, height: 800 });
    await expect(page.locator('header.topbar')).toHaveAttribute('data-fit', '');
    await page.evaluate(() => {
      const larger = new CSSStyleSheet();
      larger.replaceSync('header.topbar * { font-size: 22px !important; }');
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, larger];
    });
    await expect(page.locator('header.topbar')).not.toHaveAttribute('data-fit', '');
    await expect.poll(() => barOverrun(page, 700)).toEqual([]);
  });

  test('Grid options stays open when it is opened after a long time of day has gone by', async ({ context, page }) => {
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us - 2_000_000;
    await open(context, page, { path: `/?t=${at}`, width: 900 });
    const options = page.locator('[data-grid-options]');
    // The narrowest window in which every tool still stands in the bar.
    let width = 900;
    for (; width > 300; width -= 10) {
      await page.setViewportSize({ width, height: 800 });
      await page.waitForTimeout(60);
      if (await options.isVisible()) break;
    }
    await page.setViewportSize({ width: width + 10, height: 800 });
    await expect(options).toBeHidden();
    const time = page.locator('.grid-state time span').last();
    const was = await time.textContent();
    await time.evaluate((element) => { element.firstChild!.nodeValue = '12:59:59 PM'; });
    await expect(options).toBeVisible();
    await time.evaluate((element, was) => { element.firstChild!.nodeValue = was; }, was);
    await expect(options).toBeVisible();
    await options.click();
    await expect(page.locator('[data-grid-options-menu]')).toBeVisible();
    await page.waitForTimeout(300);
    await expect(page.locator('[data-grid-options-menu]')).toBeVisible();
  });

  test('the keyboard keeps its place when what it chose takes the control away: a tile hidden from its menu, and Arrange from Grid options', async ({ context, page }) => {
    const focusedIn = (selector: string) => page.evaluate((selector) => {
      const element = document.activeElement as HTMLElement;
      return element.matches(selector) && element.getClientRects().length > 0;
    }, selector);
    await open(context, page);
    try {
      await tile(page, 0).focus();
      await tile(page, 0).click({ button: 'right' });
      await tileMenu(page).getByRole('menuitem', { name: 'Hide' }).focus();
      await page.keyboard.press('Enter');
      await expect(page.locator('a.tile')).toHaveCount(3);
      await expect.poll(() => focusedIn('a.tile')).toBe(true);
      // Its camera goes from the grid with the menu open.
      await tile(page, 1).click({ button: 'right' });
      await expect(tileMenu(page)).toBeVisible();
      await fixture.setCameraState(ids[1], 'hidden');
      await expect(tileMenu(page)).toHaveCount(0);
      await expect.poll(() => focusedIn('a.tile')).toBe(true);
      // Grid options goes with the last camera's tools: Camera visibility has the bar to itself.
      await fixture.setCameraState(ids[2], 'hidden');
      await expect(page.locator('a.tile')).toHaveCount(1);
      await page.setViewportSize({ width: 330, height: 740 });
      await expect(page.locator('[data-grid-options]')).toBeVisible();
      await page.locator('[data-grid-options]').focus();
      await page.keyboard.press('Enter');
      await page.locator('[data-menu-item="visibility"]').focus();
      await page.keyboard.press('Enter');
      await page.locator('[data-menu-item="hide-cameras"]').focus();
      await page.keyboard.press('Enter');
      await page.locator(`[data-menu-item="${ids[3]}"]`).focus();
      await page.keyboard.press('Enter');
      await expect(page.locator('a.tile')).toHaveCount(0);
      await expect.poll(() => focusedIn('header.topbar .bar-tools button')).toBe(true);
    } finally {
      for (const id of ids) await fixture.setCameraState(id, 'active').catch(() => {});
    }
  });

  test('on a phone the tab of the page on screen shows the keyboard’s focus', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true });
    const page = await context.newPage();
    await open(context, page, { width: 390, height: 844 });
    const tab = page.locator('nav.tabbar a[aria-current="page"]');
    const look = () => tab.evaluate((element) => { const style = getComputedStyle(element); return [style.backgroundColor, style.color, style.outlineStyle]; });
    const rest = await look();
    await page.keyboard.press('Shift');
    await tab.focus();
    const focused = await look();
    expect(focused).not.toEqual(rest);
    expect(focused[2]).toBe('none');
    await context.close();
  });

  test('a menu fits the window with a long camera name, and stays in it when a name changes under it', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true });
    const page = await context.newPage();
    await open(context, page, { width: 390, height: 844 });
    await page.locator('[data-grid-options]').click();
    await page.locator('[data-menu-item="visibility"]').click();
    await page.locator('[data-menu-item="hide-cameras"]').click();
    const menu = page.locator('[data-visibility-menu="hide"]');
    const inside = () => menu.evaluate((element) => {
      const box = element.getBoundingClientRect();
      const names = [...element.querySelectorAll('.item > .label')].map((name) => name.getBoundingClientRect());
      return box.left >= 7.5 && box.right <= innerWidth - 7.5 && element.scrollWidth <= element.clientWidth && names.length === 4 && names.every((name) => name.right <= box.right);
    });
    expect(await inside()).toBe(true);
    const width = (await menu.boundingBox())!.width;
    try {
      await fixture.rename(1, 'The long drive past the old barn and the workshop to the lower gate');
      await expect(menu.getByRole('menuitem', { name: /^The long drive/ })).toHaveCount(1);
      await expect.poll(async () => (await menu.boundingBox())!.width).toBeGreaterThan(width);
      await expect.poll(inside).toBe(true);
    } finally {
      await fixture.rename(1, 'Camera 2');
    }
    await context.close();
  });

  test('with nothing in a menu to choose, Tab stays in it and Esc closes it', async ({ context, page }) => {
    const cut = await cuttable(page);
    await open(context, page);
    await cut();
    await page.locator('[data-grid-visibility]').click();
    const menu = page.locator('[data-visibility-menu]');
    for (const item of await menu.getByRole('menuitem').all()) await expect(item).toBeDisabled();
    await page.keyboard.press('Tab');
    expect(await menu.evaluate((element) => element.contains(document.activeElement))).toBe(true);
    // Choosing one does nothing.
    await page.keyboard.press('Enter');
    await expect(menu).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(page.locator('[data-grid-visibility]')).toBeFocused();
  });

  test('a tile’s menu asked for from the keyboard opens on the tile, also after a touch', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true });
    const page = await context.newPage();
    await open(context, page);
    // A finger put on a tile and lifted elsewhere: the last pointer was a touch.
    await tile(page, 0).dispatchEvent('pointerdown', { pointerType: 'touch', pointerId: 7, isPrimary: true, bubbles: true });
    await tile(page, 0).dispatchEvent('pointercancel', { pointerType: 'touch', pointerId: 7, isPrimary: true, bubbles: true });
    await tile(page, 2).focus();
    await page.keyboard.press('Shift+F10');
    // macOS has no such key; the event a browser sends for it elsewhere, with no place of its own.
    if (!(await tileMenu(page).count())) await tile(page, 2).evaluate((element) => element.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 0, clientY: 0 })));
    await expect(tileMenu(page)).toHaveAccessibleName('Camera 3');
    const [menu, at] = [(await tileMenu(page).boundingBox())!, (await box(page, 2))!];
    expect(menu.x).toBeGreaterThanOrEqual(at.x);
    expect(menu.x).toBeLessThan(at.x + at.width);
    expect(menu.y).toBeGreaterThanOrEqual(at.y);
    await page.keyboard.press('Escape');

    // Assistive technology asks with no key and no place, whatever pointer was last used.
    for (const pointerType of ['touch', 'mouse']) {
      await tile(page, 0).dispatchEvent('pointerdown', { pointerType, pointerId: 7, isPrimary: true, bubbles: true });
      await tile(page, 0).dispatchEvent('pointercancel', { pointerType, pointerId: 7, isPrimary: true, bubbles: true });
      await tile(page, 3).evaluate((element) => element.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 0, clientY: 0 })));
      await expect(tileMenu(page), pointerType).toHaveAccessibleName('Camera 4');
      expect((await tileMenu(page).boundingBox())!.x, pointerType).toBeGreaterThanOrEqual((await box(page, 3))!.x);
      await page.keyboard.press('Escape');
    }
    await context.close();
  });

  test('a line about what was done fits a phone’s window', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true });
    const page = await context.newPage();
    await open(context, page, { width: 390, height: 844 });
    try {
      await page.locator('[data-grid-options]').click();
      await page.locator('[data-menu-item="visibility"]').click();
      await page.locator('[data-menu-item="hide-cameras"]').click();
      await page.locator(`[data-visibility-menu] [data-menu-item="${ids[3]}"]`).click();
      const line = page.locator('[data-arrange-notice]');
      await expect(line).toHaveText('Camera 4 is hidden on every device. Camera visibility shows it again.');
      const place = (await line.boundingBox())!;
      expect(place.x).toBeGreaterThanOrEqual(0);
      expect(place.x + place.width).toBeLessThanOrEqual(390);
    } finally {
      await fixture.setCameraState(ids[3], 'active');
    }
    await context.close();
  });

  test('while the server can’t be reached every tile says how old its picture is, however narrow', async ({ context, page }) => {
    await open(context, page);
    try {
      await fixture.stopServer();
      await expect(page.locator('a.tile[data-stale]')).toHaveCount(4, { timeout: 20_000 });
      for (const [width, height] of [[1440, 900], [440, 300], [330, 240]]) {
        await page.setViewportSize({ width, height });
        if (width < 1440) await expect.poll(async () => (await box(page, 0))!.width).toBeLessThan(240);
        for (let index = 0; index < 4; index++) {
          const words = tile(page, index).locator('.status .detail');
          await expect(words).toHaveText(/^Last picture \d+s ago$/);
          await expect(words, `${width} px`).toBeVisible();
          const [text, all] = [(await words.boundingBox())!, (await box(page, index))!];
          expect(text.width).toBeGreaterThan(60);
          expect(text.y).toBeGreaterThanOrEqual(all.y);
        }
      }
    } finally {
      await fixture.startServer();
    }
  });

  test('in Settings the segment or class with the keyboard’s focus looks different from the one chosen at rest, with no ring', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/device`);
    const look = (target: Locator) => target.evaluate((element) => {
      const style = getComputedStyle(element);
      return { background: style.backgroundColor, outline: style.outlineStyle };
    });
    const check = async (target: Locator, control: Locator, where: string) => {
      await page.mouse.move(2, 2);
      await page.evaluate(() => (document.activeElement as HTMLElement).blur());
      const rest = await look(target);
      await page.keyboard.press('Shift');
      await control.focus();
      await expect.poll(async () => (await look(target)).background, { message: where }).not.toBe(rest.background);
      const focused = await look(target);
      expect(focused.outline, where).toBe('none');
      await page.evaluate(() => (document.activeElement as HTMLElement).blur());
      await target.hover();
      await expect.poll(async () => (await look(target)).background, { message: `${where}: hovered` }).toBe(focused.background);
    };
    const segments = async (where: string) => {
      const chosen = page.locator('.nf-seg-option:has(input:checked)');
      await expect(chosen.first()).toBeVisible();
      for (const each of await chosen.all()) await check(each, each.locator('input'), where);
    };
    await segments('This device');
    const people = page.locator('.nf-chip[aria-pressed="true"]').first();
    await check(people, people, 'a class');
    await page.goto(`${fixture.origin}/settings/viewing`);
    await segments('Viewing');
  });

  test('on a phone the ones that don’t fit are in one menu', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: browser.browserType().name() === 'chromium', viewport: { width: 390, height: 844 } });
    const page = await context.newPage();
    const errors = await open(context, page, { width: 390, height: 844 });
    expect(await shownTools(page)).toEqual(['data-grid-options', 'data-overview-toggle', 'data-arrange-toggle']);
    const options = page.locator('[data-grid-options]');
    await expect(options).toHaveAccessibleName('Grid options');
    const menu = page.locator('[data-grid-options-menu]');
    await options.tap();
    await expect(menu.getByRole('menuitem').first()).toHaveAccessibleName('Boxes');
    const figures = menu.getByRole('menuitemcheckbox', { name: 'Performance figures' });
    await expect(figures).toHaveAttribute('aria-checked', 'false');
    for (const item of await menu.locator('[role^="menuitem"]').all()) expect((await item.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    await figures.tap();
    await expect(menu).toHaveCount(0);
    await expect(page.locator('a.tile .readout').first()).toBeVisible({ timeout: 10_000 });
    // The totals are left out: each tile keeps its own figures.
    await expect(page.locator('[data-readout-totals]')).toBeHidden();
    await options.tap();
    await expect(figures).toHaveAttribute('aria-checked', 'true');
    await menu.getByRole('menuitem', { name: 'Boxes' }).tap();
    const boxes = page.locator('[data-boxes-menu]');
    await expect(boxes).toBeVisible();
    await boxes.locator('[data-boxes-setting="gridFit"][value="whole"]').check();
    await expect.poll(() => storedPictures(page)).toBe('whole');
    const place = (await boxes.boundingBox())!;
    expect(place.x).toBeGreaterThanOrEqual(0);
    expect(place.x + place.width).toBeLessThanOrEqual(390);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a right-click on a tile opens its menu, as the Mac app’s: open, a new window, a snapshot, Arrange', async ({ context, page }) => {
    const errors = await open(context, page);
    // Share is there where the browser can share a picture.
    const labels = async () => (await tileMenu(page).locator('[role="menuitem"]').allInnerTexts()).filter((label) => label !== 'Share');
    const at = (await box(page, 1))!;
    await tile(page, 1).click({ button: 'right', position: { x: 60, y: 80 } });
    await expect(tileMenu(page)).toHaveAccessibleName('Camera 2');
    expect(await labels()).toEqual(['Open', 'Open in new window', 'Save snapshot', 'Arrange cameras', 'Hide']);
    const place = (await tileMenu(page).boundingBox())!;
    expect(Math.abs(place.x - at.x - 60)).toBeLessThanOrEqual(2);
    expect(Math.abs(place.y - at.y - 80)).toBeLessThanOrEqual(2);
    // Its keys are its own: 1 opens no camera under it. Esc closes it, and the focus is where it was.
    await page.keyboard.press('1');
    await expect(page).toHaveURL(fixture.origin + '/');
    await page.keyboard.press('Escape');
    await expect(tileMenu(page)).toHaveCount(0);
    // In the bottom right corner it stays inside the window.
    await page.mouse.click(1430, 860, { button: 'right' });
    const corner = (await tileMenu(page).boundingBox())!;
    expect(corner.x + corner.width).toBeLessThanOrEqual(1440);
    expect(corner.y + corner.height).toBeLessThanOrEqual(900);
    // A press outside closes it and opens nothing.
    await page.mouse.click(300, 300);
    await expect(tileMenu(page)).toHaveCount(0);
    await expect(page).toHaveURL(fixture.origin + '/');

    // A snapshot of the picture on the tile, at its stream's size, named as the camera screen names one.
    await tile(page, 1).click({ button: 'right' });
    const [download] = await Promise.all([page.waitForEvent('download'), page.getByRole('menuitem', { name: 'Save snapshot' }).click()]);
    expect(download.suggestedFilename()).toMatch(/^Camera 2 \d{4}-\d\d-\d\d \d\d-\d\d-\d\d\.png$/);
    await expect(page.locator('[data-arrange-notice]')).toHaveText(/^Snapshot saved · Camera 2 /);
    await download.delete();

    await tile(page, 1).click({ button: 'right' });
    const [other] = await Promise.all([context.waitForEvent('page'), page.getByRole('menuitem', { name: 'Open in new window' }).click()]);
    await expect(other).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await other.close();
    await expect(page).toHaveURL(fixture.origin + '/');

    // By the keyboard: the arrows go through it and Enter chooses.
    await tile(page, 1).click({ button: 'right' });
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('ArrowUp');
    await expect(page.getByRole('menuitem', { name: 'Arrange cameras' })).toBeFocused();
    await page.keyboard.press('Enter');
    await expect(page.locator('[data-span-picker]')).toContainText('Camera 2');
    await page.keyboard.press('Escape');
    await page.keyboard.press('Escape');

    await tile(page, 1).click({ button: 'right' });
    await page.getByRole('menuitem', { name: 'Open', exact: true }).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    expect(errors).toEqual([]);
  });

  test('an admin hides a camera from its menu; a viewer has no such entry, and a recorded time has no snapshot', async ({ context, page, browser }) => {
    const errors = await open(context, page);
    await tile(page, 3).click({ button: 'right' });
    await page.getByRole('menuitem', { name: 'Hide' }).click();
    try {
      await expect(page.locator('a.tile')).toHaveCount(3);
      await expect(page.locator('[data-arrange-notice]')).toHaveText('Camera 4 is hidden on every device. Camera visibility shows it again.');
      expect((await fixture.api<{ value: { state?: string } }>('GET', `/cameras/${ids[3]}`)).value.value.state).toBe('hidden');
    } finally {
      await fixture.setCameraState(ids[3], 'active');
    }
    await expect(page.locator('a.tile')).toHaveCount(4);
    // The server refuses: its reason is said, and the camera stays.
    await page.route('**/v0/cameras/*/state', (route) => route.fulfill({ status: 409, contentType: 'application/problem+json', body: JSON.stringify({ error: { code: 'conflict', message: 'Not now.' } }) }));
    await tile(page, 3).click({ button: 'right' });
    await page.getByRole('menuitem', { name: 'Hide' }).click();
    await expect(page.locator('[data-arrange-notice]')).toHaveText(/^The server didn’t make the change/);
    await expect(page.locator('a.tile')).toHaveCount(4);

    const id = randomUUID();
    await fixture.user(id, { role: 'viewer', name: 'Menu viewer', grants: ids.map((camera_id) => ({ camera_id, live: true, playback: true })) });
    const other = await browser.newContext({ ignoreHTTPSErrors: true });
    const viewer = await other.newPage();
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await open(other, viewer, { cookie: await fixture.sessionCookie(id), path: `/?t=${now - 2_000_000}` });
    await tile(viewer, 0).click({ button: 'right' });
    await expect(tileMenu(viewer).getByRole('menuitem').filter({ hasNotText: 'Share' })).toHaveCount(4);
    await expect(viewer.getByRole('menuitem', { name: 'Hide' })).toHaveCount(0);
    await expect(viewer.getByRole('menuitem', { name: 'Save snapshot' })).toBeDisabled();
    await expect(viewer.locator('[data-grid-visibility]')).toHaveCount(0);
    await other.close();
    expect(errors.filter((error) => !error.includes('409'))).toEqual([]);
  });

  test('Camera visibility, for an admin: a menu to hide cameras and one to show the hidden ones again, also with none left', async ({ context, page, browser }) => {
    test.setTimeout(120_000);
    const errors = await open(context, page);
    const eye = page.locator('[data-grid-visibility]');
    const menu = page.locator('[data-visibility-menu]');
    const row = (index: number) => menu.locator(`[data-menu-item="${ids[index]}"]`);
    const stateOf = async (index: number) => (await fixture.api<{ value: { state?: string } }>('GET', `/cameras/${ids[index]}`)).value.value.state;
    const names = () => menu.getByRole('menuitem').evaluateAll((rows) => rows.map((each) => each.textContent!.trim()));
    const part = (which: 'hide' | 'show', on = page) => on.locator(`[data-visibility-menu] [data-menu-item="${which}-cameras"]`);
    try {
      await eye.click();
      await expect(menu).toHaveAccessibleName('Camera visibility');
      // Two menus, as in the apps: with none hidden there is only the one to hide.
      expect(await names()).toEqual(['Hide cameras']);
      await part('hide').click();
      expect(await names()).toEqual(['Camera 1', 'Camera 2', 'Camera 3', 'Camera 4']);
      await row(1).click();
      await expect(menu).toHaveCount(0);
      await expect(page.locator('a.tile')).toHaveCount(3);
      expect(await stateOf(1)).toBe('hidden');
      await expect(page.locator('[data-arrange-notice]')).toHaveText('Camera 2 is hidden on every device. Camera visibility shows it again.');
      await eye.click();
      expect(await names()).toEqual(['Hide cameras', 'Show hidden cameras']);
      await part('show').click();
      expect(await names()).toEqual(['Camera 2']);
      await row(1).click();
      await expect(page.locator('a.tile')).toHaveCount(4);
      expect(await stateOf(1)).toBe('active');
      // Not while arranging.
      await page.keyboard.press('a');
      await expect(eye).toHaveCount(0);
      await page.keyboard.press('Escape');
      await expect(eye).toBeVisible();

      // With none left on the grid it is the way back, and nothing offers the timeline.
      for (const id of ids) await fixture.setCameraState(id, 'hidden');
      await expect(page.locator('[data-grid-empty="none-active"]')).toBeVisible();
      expect(await shownTools(page)).toEqual(['Settings', 'data-grid-visibility']);
      await expect(page.locator('[data-overview-toggle]')).toHaveCount(0);
      await eye.click();
      await part('show').click();
      await row(2).click();
      await expect(page.locator('a.tile')).toHaveCount(1);

      // On a phone it is in Grid options; with no camera on the grid it has the bar to itself.
      const phone = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 340, height: 740 }, hasTouch: true, isMobile: true });
      const small = await phone.newPage();
      await useLoopbackApp(phone, fixture.origin);
      await phone.addCookies([admin]);
      await small.goto(fixture.origin + '/');
      await expect(small.locator('a.tile')).toHaveCount(1);
      await expect(small.locator('[data-grid-visibility]')).toBeHidden();
      await small.locator('[data-grid-options]').click();
      await small.locator('[data-grid-options-menu] [data-menu-item="visibility"]').click();
      await part('hide', small).click();
      await small.locator(`[data-visibility-menu] [data-menu-item="${ids[2]}"]`).click();
      await expect(small.locator('a.tile')).toHaveCount(0);
      await small.locator('[data-grid-visibility]').click();
      await part('show', small).click();
      await small.locator(`[data-visibility-menu] [data-menu-item="${ids[0]}"]`).click();
      await expect(small.locator('a.tile')).toHaveCount(1);
      await phone.close();
    } finally {
      for (const [index, id] of ids.entries()) if ((await stateOf(index)) !== 'active') await fixture.setCameraState(id, 'active');
    }
    expect(errors).toEqual([]);
  });

  test('on a camera the Boxes button is its icon alone, as on the Mac, still named', async ({ context, page }) => {
    await open(context, page);
    await tile(page, 0).click();
    const button = page.locator('[data-camera-bar] [data-boxes-button]');
    await expect(button).toHaveAccessibleName('Boxes');
    await expect(button).toHaveText('');
    await expect(button.locator('svg.ic')).toBeVisible();
    const drawn = () => button.locator('.ic path').getAttribute('d');
    const on = await drawn();
    await page.keyboard.press('b');
    await expect(button).toHaveAccessibleName('Boxes off');
    expect(await drawn()).not.toBe(on);
    await page.keyboard.press('b');
  });

  test('a focused control looks like a hovered one, with no ring; a hovered or focused tile has a lighter name bar; the title says which screen', async ({ context, page }) => {
    const errors = await open(context, page);
    await expect(page).toHaveTitle('Cameras · Spywake');
    const look = (selector: string) => page.locator(selector).first().evaluate((element) => {
      const style = getComputedStyle(element);
      return { outline: style.outlineStyle === 'none' ? 'none' : style.outlineColor, background: style.backgroundColor, color: style.color, shadow: style.boxShadow };
    });
    const settled = () => page.waitForTimeout(250);
    for (const selector of ['[data-performance-toggle]', '[data-grid-boxes]', '[data-arrange-toggle]', 'header.topbar a.settings-link', 'header.topbar .tab:not([aria-current])']) {
      await page.locator(selector).first().hover();
      await settled();
      const hovered = await look(selector);
      expect(hovered.background, selector).not.toBe('rgba(0, 0, 0, 0)');
      await page.mouse.move(720, 896);
      await settled();
      // The keyboard's focus, as Tab gives it.
      await page.keyboard.press('Shift');
      await page.locator(selector).first().focus();
      await settled();
      expect(await look(selector), selector).toEqual(hovered);
      expect(hovered.outline, selector).toBe('none');
    }
    const bar = () => tile(page, 0).locator('.foot').evaluate((element) => getComputedStyle(element).backgroundImage);
    const lines = () => tile(page, 0).evaluate((element) => ({ inside: getComputedStyle(element, '::before').boxShadow, ring: getComputedStyle(element).boxShadow, outline: getComputedStyle(element).outlineStyle }));
    await page.mouse.move(720, 20);
    await page.evaluate(() => (document.activeElement as HTMLElement).blur());
    const rest = await bar();
    await tile(page, 0).hover();
    const hovered = await bar();
    expect(hovered).not.toBe(rest);
    await page.mouse.move(720, 20);
    expect(await bar()).toBe(rest);
    await page.keyboard.press('Shift');
    await tile(page, 0).focus();
    expect(await bar()).toBe(hovered);
    expect(await lines()).toEqual({ inside: 'none', ring: 'none', outline: 'none' });
    expect(errors).toEqual([]);
  });
});

test('on a server without detection the Boxes button says nothing of boxes being off, nor of B', async ({ context, page }) => {
  test.setTimeout(120_000);
  const fixture = await RecorderFixture.start(1, 'h264');
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.addInitScript(() => localStorage.setItem('sw.device.boxes', 'false'));
    await page.goto(fixture.origin + '/');
    const button = page.locator('[data-grid-boxes]');
    await expect(button).toHaveAccessibleName('Boxes');
    await expect(button).toHaveAttribute('aria-keyshortcuts', 'W');
    await expect(button).toHaveAttribute('title', 'How the pictures fit (W)');
    await button.click();
    await expect(page.locator('[data-boxes-menu] legend')).toHaveText(/^Picture\s*W$/);
  } finally {
    await fixture.close();
  }
});
