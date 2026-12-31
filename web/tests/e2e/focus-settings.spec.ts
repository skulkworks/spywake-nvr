import { expect, test, type Cookie, type Page } from '@playwright/test';
import { focusedNow, tabThrough } from './focus-look';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Nothing draws a focus ring: on every settings page, and in the sheets
// and menus they open, Tab goes through every control and each one it reaches has to look different from how it looks at
// rest, clearly enough to find (focus-look.ts). Nothing here saves or opens a picture of a camera.

test.describe('the keyboard’s focus in Settings', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(page: Page, address: string) {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    await page.goto(fixture.origin + address);
    await expect(page.locator('[data-settings-page]')).toBeVisible();
    await page.waitForTimeout(600);
  }

  /** Opens something from the keyboard, so that what it opens knows the keyboard is in use. */
  async function press(page: Page, selector: string) {
    await page.keyboard.press('Shift');
    await page.locator(selector).first().focus();
    await page.keyboard.press('Enter');
  }

  for (const section of ['cameras', 'recording', 'detection', 'notifications', 'viewing', 'storage', 'people', 'server', 'device', 'account']) {
    test(`on the ${section} page`, async ({ page }) => {
      await open(page, `/settings/${section}`);
      await tabThrough(page, section, { least: 11, most: 120 });
    });
  }

  test('on a camera’s page, and in the zone editor', async ({ page }) => {
    await open(page, `/settings/cameras/${fixture.cameras[0].id}`);
    await tabThrough(page, 'a camera', { least: 30, most: 160 });
    await press(page, '[data-add-zone]');
    await expect(page.locator('[data-outline-canvas]')).toBeVisible();
    await focusedNow(page, 'zone editor, as it opens');
    // Three points and the outline closed, all from the keyboard.
    await page.keyboard.press('Shift');
    await page.locator('[data-outline-canvas]').focus();
    for (const keys of [['Enter'], ['Shift+ArrowRight', 'Shift+ArrowRight', 'Enter'], ['Shift+ArrowDown', 'Shift+ArrowDown', 'Enter']]) for (const key of keys) await page.keyboard.press(key);
    await tabThrough(page, 'zone editor', { least: 8, most: 40 });
  });

  /** Each sheet: the page it is on, what opens it, and how many controls it has at least. */
  const SHEETS: readonly [string, string, number][] = [
    ['cameras', '[data-add-cameras]', 2], ['cameras', '[data-remove-camera]', 2], ['recording', '[data-new-preset]', 2],
    ['notifications', '[data-rule-new]', 5], ['notifications', '[data-channel-new]', 5], ['storage', '[data-location-add]', 3],
    ['people', '[data-people-add]', 3], ['people', '[data-key-new]', 3], ['device', '[data-sign-out-here]', 2],
  ];
  for (const [section, opener, least] of SHEETS) {
    test(`in the sheet ${opener} opens`, async ({ page }) => {
      await open(page, `/settings/${section}`);
      await press(page, opener);
      await expect(page.getByRole('dialog').first()).toBeVisible();
      const first = await focusedNow(page, `${opener}, as it opens`);
      const rest = await tabThrough(page, opener, { least: 1, most: 60 });
      expect(rest.length + (first ? 1 : 0), 'controls reached').toBeGreaterThanOrEqual(least);
    });
  }

  test('in a rule for one camera, whose list of cameras is a button with a chevron', async ({ page }) => {
    await open(page, '/settings/notifications');
    await press(page, '[data-rule-new]');
    const cameras = page.getByRole('dialog').getByRole('button', { name: /cameras/i }).and(page.locator('.nf-select'));
    await expect(cameras.first()).toBeVisible();
    await page.keyboard.press('Shift');
    await cameras.first().focus();
    expect((await focusedNow(page, 'the list of cameras'))?.name).toContain('nf-select');
  });

  test('on the button that destroys something, once it can be pressed', async ({ page }) => {
    await open(page, '/settings/cameras');
    await press(page, '[data-remove-camera]');
    await expect(page.locator('[data-remove-confirm]')).toBeEnabled();
    await page.locator('[data-remove-confirm]').focus();
    expect((await focusedNow(page, 'Remove'))?.name).toContain('danger');
    await page.goto(fixture.origin + '/settings/device');
  });

  test('in a pop-up menu', async ({ page }) => {
    await open(page, '/settings/recording');
    await press(page, '[data-popup-button]');
    await expect(page.locator('[data-popup-list]')).toBeVisible();
    for (let at = 0; at < 3; at++) {
      expect(await focusedNow(page, 'pop-up menu')).not.toBeNull();
      await page.keyboard.press('ArrowDown');
    }
  });
});
