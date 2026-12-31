import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A control that goes away, or can't be pressed any more, with the keyboard on it hands the focus to the nearest control
// that makes sense (src/ui/pass-focus.ts), never to the page: from there Tab would start again at the top, and a sheet's
// or a list's own keys would no longer be heard. Each test presses a control from the keyboard and reads where the focus
// is once it has gone. Nothing here saves or opens a picture of a camera.

const S = 1_000_000;

test.describe('where the focus goes when its control does', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let events: IncidentItem[];

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    const at = (await fixture.api<Info>('GET', '/info')).value.now_us + 4 * S;
    await fixture.scriptAnalysis([{ from_us: at, to_us: at + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] }]);
    await expect.poll(async () => {
      events = (await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=desc&limit=50')).value.items.filter((item) => item.end_us != null);
      return new Set(events.map((event) => event.camera_id)).size;
    }, { timeout: 120_000, message: 'one closed event on each camera' }).toBe(2);
    await fixture.scriptAnalysis([]);
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(page: Page, address: string) {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 600_000; });
    await page.goto(fixture.origin + address);
  }

  async function press(page: Page, selector: string) {
    await page.keyboard.press('Shift');
    await page.locator(selector).first().focus();
    await expect(page.locator(selector).first()).toBeFocused();
    await page.keyboard.press('Enter');
  }

  test('Go live, in the dock and over the picture', async ({ page }) => {
    await open(page, `/camera/${fixture.cameras[0].id}?panel=1`);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await page.waitForTimeout(1_000);
    await page.keyboard.press('ArrowLeft');
    await press(page, '[data-go-live]');
    await expect(page.locator('[data-go-live]')).toHaveCount(0);
    await expect(page.locator('[data-camera-dock] [data-play]')).toBeFocused();
    await page.evaluate(() => (document.activeElement as HTMLElement).blur());
    await page.keyboard.press('ArrowLeft');
    await expect(page.locator('[data-go-live]')).toBeVisible();
    await page.keyboard.press('t');
    // The play bar, and Go live in it, shows while the mouse is over the picture.
    await page.mouse.move(600, 300);
    await page.mouse.move(620, 310);
    await press(page, '[data-picture-go-live]');
    await expect(page.locator('[data-picture-go-live]')).toHaveCount(0);
    await expect(page.locator('[data-timeline-button]')).toBeFocused();
  });

  test('30 s forward, as it reaches live', async ({ page }) => {
    await open(page, `/camera/${fixture.cameras[0].id}?panel=1`);
    await expect(page.locator('[data-camera-dock]')).toBeVisible();
    await page.waitForTimeout(1_000);
    await page.keyboard.press('ArrowLeft');
    await expect(page.locator('[data-jump="forward"]')).toBeEnabled();
    await press(page, '[data-jump="forward"]');
    await expect(page.locator('[data-jump="forward"]')).toBeDisabled({ timeout: 10_000 });
    await expect(page.locator('[data-jump="back"]')).toBeFocused();
  });

  test('Next and Previous event at the ends of the list, then closing the player', async ({ page }) => {
    await open(page, `/events?ev=${events[0].id}`);
    await expect(page.locator('[data-player-previous]')).toBeDisabled({ timeout: 20_000 });
    const next = page.locator('[data-player-next]');
    const previous = page.locator('[data-player-previous]');
    await expect(next).toBeEnabled();
    await press(page, '[data-player-next]');
    // To the last row, however many there are.
    for (let step = 0; step < events.length && !(await previous.evaluate((element) => element === document.activeElement)); step++) {
      await page.waitForTimeout(400);
      if (await next.isEnabled()) await page.keyboard.press('Enter');
    }
    await expect(next).toBeDisabled();
    await expect(previous).toBeFocused();
    for (let step = 0; step < events.length && !(await next.evaluate((element) => element === document.activeElement)); step++) {
      await page.keyboard.press('Enter');
      await page.waitForTimeout(400);
    }
    await expect(previous).toBeDisabled();
    await expect(next).toBeFocused();
    await press(page, '[data-close-player]');
    await expect(page.locator('[data-close-player]')).toHaveCount(0);
    await expect(page.locator('[data-events-browser] [data-event-row]').first()).toBeFocused();
  });

  test('Clear filters where nothing matches, in Events and in a camera’s own list', async ({ page }) => {
    await open(page, '/events?classes=animal');
    await expect(page.locator('[data-empty-clear]')).toBeVisible({ timeout: 15_000 });
    await press(page, '[data-empty-clear]');
    await expect(page.locator('[data-empty-clear]')).toHaveCount(0);
    await expect(page.locator('[data-open-filters]')).toBeFocused();
    await page.goto(`${fixture.origin}/camera/${fixture.cameras[0].id}?events=1`);
    await press(page, '[data-events-list] [data-class-chip="animal"]');
    await press(page, '[data-events-list] [data-clear-filters]');
    await expect(page.locator('[data-events-list] [data-clear-filters]')).toHaveCount(0);
    await expect(page.locator('[data-events-list] [data-class-chip]').first()).toBeFocused();
  });

  test('Retry now on a server out of reach keeps the focus while it tries, and hands it to the screen that opens', async ({ page }) => {
    let answer: 'refuse' | 'wait' | 'yes' = 'refuse';
    let go = () => {};
    await page.route('**/v0/session', async (route) => {
      if (answer === 'refuse') return route.abort('connectionrefused');
      if (answer === 'wait') await new Promise<void>((done) => { go = done; });
      return route.fallback();
    });
    await open(page, '/');
    const retry = page.getByRole('button', { name: 'Retry now' });
    await expect(retry).toBeVisible();
    answer = 'wait';
    await press(page, '.retry');
    await expect(page.locator('[data-unreachable-retry]')).toHaveText('Trying again…');
    await page.waitForTimeout(300);
    await expect(retry).toBeFocused();
    go();
    await expect(page.locator('a.tile')).toHaveCount(2, { timeout: 15_000 });
    await expect(page.locator('main[data-screen="grid"]')).toBeFocused();
  });

  test('Try again on an event’s picture keeps the focus while it asks, and hands it on once the picture is there', async ({ page }) => {
    const event = events.find((each) => each.camera_id === fixture.cameras[1].id && each.snapshot)!;
    expect(event, 'an event with a picture').toBeTruthy();
    let refuse = true;
    let go = () => {};
    await page.route('**/v0/snapshots/*', async (route) => {
      if (new URL(route.request().url()).searchParams.has('crop')) return route.fallback();
      if (refuse) return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Not now' }) });
      await new Promise<void>((done) => { go = done; });
      return route.fallback();
    });
    await fixture.setCameraState(event.camera_id, 'disabled');
    try {
      await open(page, `/camera/${event.camera_id}?ev=${event.id}`);
      const again = page.locator('[data-snapshot-retry]');
      await expect(again).toBeVisible({ timeout: 15_000 });
      refuse = false;
      await press(page, '[data-snapshot-retry]');
      await page.waitForTimeout(300);
      await expect(again).toBeFocused();
      go();
      await expect(again).toHaveCount(0, { timeout: 15_000 });
      await expect(page.locator('[data-see-events]')).toBeFocused();
    } finally {
      await fixture.setCameraState(event.camera_id, 'active');
    }
  });
});
