import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { IncidentPage, Info } from '../../src/lib/sw/api';
import { focusedNow, tabThrough } from './focus-look';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Nothing draws a focus ring: on the camera screen, live and with the
// timeline and the events up and away from live, in the menus of its dock, and in the events browser and its player, Tab
// goes through every control and each one it reaches has to look different from how it looks at rest, clearly enough to
// find (focus-look.ts). Nothing here saves or opens a picture of a camera.

const S = 1_000_000;

test.describe('the keyboard’s focus on the camera screen and in Events', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us + 4 * S;
    await fixture.scriptAnalysis([{ from_us: at, to_us: at + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] }]);
    await expect.poll(async () => (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object&order=desc&limit=50`)).value.items.some((item) => item.end_us != null),
      { timeout: 120_000, message: 'one closed event' }).toBe(true);
    await fixture.scriptAnalysis([]);
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(page: Page, address: string) {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    // The overlay's fading is another spec's: here it must not go away between two Tabs.
    await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 600_000; });
    await page.goto(fixture.origin + address);
    await page.waitForTimeout(1_000);
  }

  async function press(page: Page, selector: string) {
    await page.keyboard.press('Shift');
    await page.locator(selector).first().focus();
    await page.keyboard.press('Enter');
  }

  test('the camera live', async ({ page }) => {
    await open(page, `/camera/${id}`);
    await expect(page.locator('[data-camera-bar]')).toBeVisible();
    await tabThrough(page, 'camera live', { least: 10 });
  });

  test('the camera with its timeline and its events up, away from live', async ({ page }) => {
    await open(page, `/camera/${id}?panel=1&events=1`);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await expect(page.locator('[data-events-list] [data-event-row]')).toHaveCount(1, { timeout: 15_000 });
    await page.keyboard.press('ArrowLeft');
    await expect(page.locator('[data-camera-dock] [data-go-live]')).toBeVisible({ timeout: 15_000 });
    const names = (await tabThrough(page, 'camera, timeline, events', { least: 25 })).map((each) => each.name).join('\n');
    for (const one of ['Go live', 'button[button].ev', 'chipbtn', 'input[range]', 'track']) expect(names).toContain(one);
  });

  test('the menus of the dock, and the camera’s own', async ({ page }) => {
    await open(page, `/camera/${id}?panel=1`);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    for (const button of ['[data-span-button]', '[data-speed]', '[data-save]', '[data-dock-day]']) {
      if (await page.locator(button).count() === 0 || await page.locator(button).first().isDisabled()) continue;
      await press(page, button);
      await expect(page.locator('[data-camera-dock] [role="menu"], [data-camera-dock] [role="dialog"], [data-layer]').first()).toBeVisible();
      await focusedNow(page, `${button}, as it opens`);
      // Its other controls: the calendar has none here, with one day of recordings.
      await tabThrough(page, button, { most: 40, least: button === '[data-dock-day]' ? 0 : 1 });
      await page.keyboard.press('Escape');
    }
    // With Option too, as Safari's Tab needs it to reach a button, it goes round the menu and never out of it.
    await press(page, '[data-span-button]');
    const items = page.locator('[data-dock-menu="span"] button');
    await expect(items.first()).toBeVisible();
    const count = await items.count();
    expect(count).toBeGreaterThan(3);
    const at = () => items.evaluateAll((all) => all.indexOf(document.activeElement as HTMLElement));
    const first = await at();
    for (const key of ['Alt+Tab', 'Alt+Shift+Tab']) {
      const visited = new Set<number>();
      for (let step = 0; step < count; step++) {
        await page.keyboard.press(key);
        visited.add(await at());
      }
      expect([...visited].sort((a, b) => a - b), `every span, once, with ${key}`).toEqual([...Array(count).keys()]);
      expect(await at()).toBe(first);
    }
    await page.keyboard.press('Escape');
    await press(page, '[data-switcher-button]');
    await expect(page.locator('[data-switcher]')).toBeVisible();
    await tabThrough(page, 'camera list', { least: 1, most: 6 });
    await page.keyboard.press('Escape');
    await press(page, '[data-boxes-button]');
    await expect(page.locator('[data-boxes-menu]')).toBeVisible();
    await tabThrough(page, 'Boxes menu', { least: 8 });
  });

  test('the events browser, its filters and its player', async ({ page }) => {
    await open(page, '/events');
    const row = page.locator('[data-events-browser] [data-event-row]').first();
    await expect(row).toBeVisible({ timeout: 15_000 });
    await tabThrough(page, 'events browser', { least: 20 });
    await press(page, '[data-open-filters]');
    await tabThrough(page, 'events filters', { least: 5 });
    await page.keyboard.press('Escape');
    // Clear goes away as it is pressed, and leaves the focus on Filters beside it.
    await press(page, '[data-filter-bar] .chipbtn');
    await press(page, '[data-clear-filters]');
    await expect(page.locator('[data-clear-filters]')).toHaveCount(0);
    await expect(page.locator('[data-open-filters]')).toBeFocused();
    await row.click();
    await page.mouse.move(720, 2);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await page.evaluate(() => { delete (window as { __focusSeen?: unknown }).__focusSeen; });
    await tabThrough(page, 'events browser with its player', { least: 30 });
  });
});
