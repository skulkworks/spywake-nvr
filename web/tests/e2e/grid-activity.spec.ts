import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// Activity on grid tiles: a fixture incident open on a camera outlines its tile in the class colour and
// names the class in a chip; it goes out when the incident ends; the device's setting turns both off and is kept.
// Against a loopback fixture server with the fake detector (`SW_TEST_ANALYSIS`), whose every box is a person and is
// seen by every camera. Every context goes through useLoopbackApp before its first page, and every browser is the
// project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. No picture or screenshot is taken:
// assertions read DOM attributes, text and computed styles only.

const S = 1_000_000;
/** `--sw-person` (orange), as a computed colour. */
const PERSON = 'rgb(255, 116, 0)';
/** `--sw-box-halo`, as a computed colour. */
const HALO = 'rgba(0, 0, 0, 0.55)';

type TestWindow = Window & {
  __cspViolations?: string[];
  swGridPictures?: () => { cameras: Record<string, { pictured: boolean }> };
  swCameraPicture?: () => { pictured: boolean };
  swGridActivity?: () => { setting: boolean; known: boolean; open: number; lit: number };
  swGridReadout?: () => unknown;
  swDiagnostics?: boolean;
};

/**
 * Collects content-policy violations, page errors and console errors. Turns the page's diagnostics switch on before it
 * loads, so the grid registers its test hooks (`swGridActivity`).
 */
async function watchPolicy(page: Page) {
  await page.addInitScript(() => { (window as TestWindow).swDiagnostics = true; });
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as TestWindow).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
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

/** A box walking across the picture: the fake detector reports it as a person on every camera. */
function walk(fromUs: number, toUs: number): ScriptedBox {
  return { from_us: fromUs, to_us: toUs, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] };
}

/** What every tile shows of activity, by camera ID: read from the DOM and computed styles, never the picture. */
function activity(page: Page) {
  return page.evaluate(() => Object.fromEntries([...document.querySelectorAll<HTMLElement>('a.tile')].map((tile) => {
    const outline = tile.querySelector<HTMLElement>('[data-activity-outline]');
    const chip = tile.querySelector<HTMLElement>('[data-activity-chip]');
    const line = outline && getComputedStyle(outline);
    return [tile.dataset.camera!, {
      cls: tile.dataset.activity ?? null,
      label: tile.getAttribute('aria-label'),
      outline: line && {
        colour: line.outlineColor, style: line.outlineStyle, width: line.outlineWidth, offset: line.outlineOffset,
        halo: line.boxShadow, events: line.pointerEvents,
      },
      chip: chip && { text: chip.textContent?.trim() ?? '', colour: getComputedStyle(chip).color, caps: getComputedStyle(chip).textTransform },
    }];
  })));
}

/**
 * Waits until the grid's page has read at least `open` incidents from its mirror (the snapshot or the changes after
 * it), whatever the setting: only then does a tile without an outline say anything about the setting.
 */
async function incidentsRead(page: Page, open: number) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swGridActivity?.() ?? null), { timeout: 15_000 })
    .toMatchObject({ known: true, open: expect.any(Number) });
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swGridActivity?.().open ?? 0), { timeout: 15_000 })
    .toBeGreaterThanOrEqual(open);
}

/** Waits for the grid's first picture, so its media connection is open before a test leaves the page. */
async function pictureUp(page: Page) {
  await expect.poll(() => page.evaluate(() => Object.values((window as TestWindow).swGridPictures?.().cameras ?? {})
    .some((camera) => camera.pictured)), { timeout: 30_000 }).toBe(true);
}

/**
 * Waits until the camera screen's live view has drawn its first picture, so its media socket is open before the test
 * leaves it: WebKit reports a socket closed while still connecting on the console.
 */
async function cameraPictureUp(page: Page) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().pictured ?? false), { timeout: 30_000 }).toBe(true);
}

test.describe('activity on grid tiles', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let ids: string[];

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    ids = fixture.cameras.map((camera) => camera.id);
    // Short pre-roll and post-roll, so an incident ends a few seconds after its last sighting.
    for (const id of ids) {
      const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
      const main = [
        ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
        { key: 'pre_roll_us', value: 2 * S },
        { key: 'post_roll_us', value: 3 * S },
      ];
      await fixture.api('PUT', `/cameras/${id}`, { ...current.value.value, settings: { main, sub: current.value.value.settings.sub } },
        { 'If-Match': current.etag ?? '' });
    }
  });

  test.afterEach(async () => {
    // Every test starts with nothing seen: end whatever a test opened, and wait for the server to close it.
    await fixture.scriptAnalysis([]);
    await expect.poll(() => openIncidents(), { timeout: 30_000, message: 'incidents still open after a test' }).toBe(0);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function openIncidents() {
    const page = await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=desc&limit=50');
    return page.value.items.filter((item) => item.end_us == null).length;
  }

  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watchPolicy(page);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    await pictureUp(page);
    return policy;
  }

  /** Starts a person walking on every camera for `seconds`, and waits until both tiles are lit. */
  async function personSeen(page: Page, seconds = 40) {
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([walk(now, now + seconds * S)]);
    await expect.poll(async () => Object.values(await activity(page)).map((tile) => tile.cls), { timeout: 45_000 })
      .toEqual(['person', 'person']);
  }

  test('a fixture active incident lights the tile in the person colour, and it goes out when the incident ends', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page);
    // Nothing seen: no outline, no chip, nothing said.
    for (const tile of Object.values(await activity(page))) expect(tile).toMatchObject({ cls: null, outline: null, chip: null });

    await personSeen(page);
    await expect.poll(() => openIncidents(), { timeout: 10_000 }).toBeGreaterThanOrEqual(2);
    const tiles = await activity(page);
    for (const id of ids) {
      expect(tiles[id].outline).toEqual({ colour: PERSON, style: 'solid', width: '2px', offset: '-3px', halo: `${HALO} 0px 0px 0px 4px inset`, events: 'none' });
      expect(tiles[id].chip).toEqual({ text: 'Person', colour: PERSON, caps: 'uppercase' });
      expect(tiles[id].label).toMatch(/^Camera \d, Live, Person event now$/);
    }

    // The person leaves: the incident ends after its post-roll, and the tile goes out.
    await fixture.scriptAnalysis([]);
    await expect.poll(async () => Object.values(await activity(page)).map((tile) => [tile.cls, tile.outline, tile.chip]), { timeout: 30_000 })
      .toEqual([[null, null, null], [null, null, null]]);
    expect(Object.values(await activity(page)).map((tile) => tile.label)).toEqual(['Camera 1, Live', 'Camera 2, Live']);
    await policy('after the incident ended');
  });

  test('the setting turned off hides the outline and the chip while the incident lasts, and survives a reload', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page);
    await personSeen(page, 60);

    // Settings → This device: the top bar's link opens Settings, and This device is its own page in the sidebar.
    await page.locator('a.settings-link').click();
    await page.locator('nav[data-settings-nav] a[data-settings-link="device"]').click();
    const toggle = page.getByRole('switch', { name: 'Activity on camera tiles', exact: true });
    await expect(toggle).toHaveAccessibleName('Activity on camera tiles');
    await expect(toggle).toHaveAccessibleDescription(
      // Settings → This device writes it with a typographic apostrophe, as the rest of Settings does.
      'While a person, vehicle or animal event is going on, its camera’s tile is outlined in that colour and names the class.');
    await expect(toggle).toBeChecked();
    await toggle.click();
    await expect(toggle).not.toBeChecked();
    // Written under its own key as it changes.
    expect(await page.evaluate(() => localStorage.getItem('sw.device.tileActivity'))).toBe('false');

    await page.getByRole('link', { name: 'Cameras' }).first().click();
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    await expect.poll(() => openIncidents(), { timeout: 10_000 }).toBeGreaterThanOrEqual(2);
    for (const tile of Object.values(await activity(page))) expect(tile).toMatchObject({ cls: null, outline: null, chip: null });

    await page.reload();
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    await pictureUp(page);
    await expect.poll(() => openIncidents(), { timeout: 10_000 }).toBeGreaterThanOrEqual(2);
    // The reloaded page has read the open incidents from its mirror's snapshot: with the setting on they would light.
    await incidentsRead(page, 2);
    expect(await page.evaluate(() => (window as TestWindow).swGridActivity!())).toMatchObject({ setting: false, lit: 0 });
    for (const tile of Object.values(await activity(page))) expect(tile).toMatchObject({ cls: null, outline: null, chip: null });
    expect(Object.values(await activity(page)).map((tile) => tile.label)).toEqual(['Camera 1, Live', 'Camera 2, Live']);

    // On again, from the section's own address: the heading names it, with no breadcrumb above it. The tiles light
    // at once, the incidents still open.
    await page.goto(fixture.origin + '/settings/device');
    await expect(page.getByRole('heading', { name: 'This device', exact: true })).toBeVisible();
    await expect(page.locator('main[data-screen="settings"] .detail')).toHaveCount(0);
    await page.getByRole('switch', { name: 'Activity on camera tiles', exact: true }).click();
    await page.getByRole('link', { name: 'Cameras' }).first().click();
    await expect.poll(async () => Object.values(await activity(page)).map((tile) => tile.cls), { timeout: 10_000 }).toEqual(['person', 'person']);
    expect(await page.evaluate(() => localStorage.getItem('sw.device.tileActivity'))).toBe('true');
    await pictureUp(page);
    await policy('after turning it off and on');
  });

  test('a tab that was on a camera while another tab turned the setting off comes back to the grid with it off', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page);
    await personSeen(page, 60);

    // Tab A opens a camera: nothing on that screen follows the setting.
    await page.locator('body').press('1');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    await cameraPictureUp(page);

    // Tab B turns the setting off.
    const other = await context.newPage();
    const otherPolicy = await watchPolicy(other);
    await other.goto(fixture.origin + '/settings/device');
    await other.getByRole('switch', { name: 'Activity on camera tiles', exact: true }).click();
    await expect(other.getByRole('switch', { name: 'Activity on camera tiles', exact: true })).not.toBeChecked();
    // Tab B's change is written as it is made.
    expect(await other.evaluate(() => localStorage.getItem('sw.device.tileActivity'))).toBe('false');
    await otherPolicy('tab B after turning it off');
    await other.close();

    // Tab A goes back to the grid without a reload: the incidents are still open, and no tile is lit.
    await page.goBack();
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    await pictureUp(page);
    await expect.poll(() => openIncidents(), { timeout: 10_000 }).toBeGreaterThanOrEqual(2);
    await incidentsRead(page, 2);
    expect(await page.evaluate(() => (window as TestWindow).swGridActivity!())).toMatchObject({ setting: false, lit: 0 });
    for (const tile of Object.values(await activity(page))) expect(tile).toMatchObject({ cls: null, outline: null, chip: null });
    await policy('tab A back on the grid');
  });

  test('an ordinary page, without the diagnostics switch, registers no grid test hook', async ({ context, page }) => {
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile[data-tone]')).toHaveCount(2);
    await pictureUp(page);
    await personSeen(page);
    expect(await page.evaluate(() => {
      const w = window as TestWindow;
      return { diagnostics: w.swDiagnostics ?? null, activity: typeof w.swGridActivity, readout: typeof w.swGridReadout };
    })).toEqual({ diagnostics: null, activity: 'undefined', readout: 'undefined' });
  });

  test('on lit tiles the number keys, focus and a click still work', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page);
    await personSeen(page, 60);
    const tile = (id: string) => page.locator(`a.tile[data-camera="${id}"]`);

    // 2 opens the second camera; back on the grid it is still lit.
    await page.locator('body').press('2');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await cameraPictureUp(page);
    await page.goBack();
    await expect.poll(async () => Object.values(await activity(page)).map((t) => t.cls), { timeout: 10_000 }).toEqual(['person', 'person']);
    await pictureUp(page);

    // Focus moves from tile to tile: its name bar lightens, as under the pointer, and nothing is drawn round it, which
    // would read as part of the person's outline.
    await tile(ids[0]).focus();
    await page.keyboard.press(browserName === 'webkit' ? 'Alt+Tab' : 'Tab');
    expect(await page.evaluate(() => (document.activeElement as HTMLElement | null)?.dataset.camera)).toBe(ids[1]);
    const ring = await page.evaluate((id) => {
      const element = document.querySelector<HTMLElement>(`a.tile[data-camera="${id}"]`)!;
      return { ring: getComputedStyle(element).boxShadow, rim: getComputedStyle(element, '::before').boxShadow };
    }, ids[1]);
    expect(ring).toEqual({ ring: 'none', rim: 'none' });
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[1]}`);
    await cameraPictureUp(page);
    await page.goBack();
    await expect(page.locator('a.tile[data-activity="person"]')).toHaveCount(2, { timeout: 10_000 });
    await pictureUp(page);

    // A click on the outline's edge opens the camera: the outline takes no clicks.
    const box = (await tile(ids[0]).boundingBox())!;
    await page.mouse.click(box.x + 2, box.y + box.height / 2);
    await expect(page).toHaveURL(`${fixture.origin}/camera/${ids[0]}`);
    await cameraPictureUp(page);
    await page.goBack();
    await expect(page.locator('a.tile')).toHaveCount(2);
    await pictureUp(page);
    await policy('after keys, focus and clicks');
  });
});
