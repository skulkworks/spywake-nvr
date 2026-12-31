import { expect, test, type Cookie, type Page } from '@playwright/test';
import { focusedNow, tabThrough } from './focus-look';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Nothing draws a focus ring: on the grid, in what it opens and on the
// sign-in card, Tab goes through every control and each one it reaches has to look different from how it looks at rest,
// clearly enough to find (focus-look.ts). Then the two cases where a control must not look so, and where an outline must
// be there: after a finger's tap, and in Windows' high contrast mode. Nothing here saves or opens a picture of a camera.

test.describe('the keyboard’s focus on the grid and at sign-in', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => { await fixture?.close(); });

  async function open(page: Page, address = '/') {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await useLoopbackApp(page.context(), fixture.origin);
    await page.context().addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + address);
    await expect(page.locator('a.tile')).toHaveCount(2);
    await page.waitForTimeout(500);
  }

  /** Opens something from the keyboard, so that what it opens knows the keyboard is in use. */
  async function press(page: Page, selector: string) {
    await page.keyboard.press('Shift');
    await page.locator(selector).first().focus();
    await page.keyboard.press('Enter');
  }

  test('the top bar and the tiles, with the tools off and on', async ({ page }) => {
    await open(page);
    const names = (await tabThrough(page, 'grid', { least: 12 })).map((each) => each.name);
    expect(names.filter((name) => name.startsWith('a.tile'))).toHaveLength(2);
    // On: the performance figures and the timeline of all cameras.
    await page.keyboard.press('i');
    await page.keyboard.press('t');
    await expect(page.locator('[data-overview]')).toBeVisible();
    await page.evaluate(() => { delete (window as { __focusSeen?: unknown }).__focusSeen; });
    await tabThrough(page, 'grid with its timeline', { least: 19 });
  });

  test('the Boxes menu, the keyboard’s sheet and the visibility menu', async ({ page }) => {
    await open(page);
    await press(page, '[data-grid-boxes]');
    await expect(page.locator('[data-boxes-menu]')).toBeVisible();
    await tabThrough(page, 'Boxes menu', { least: 8 });
    await page.keyboard.press('Escape');
    await page.keyboard.press('?');
    await tabThrough(page, 'keys sheet');
    await page.keyboard.press('Escape');
    await press(page, '[data-grid-visibility]');
    await expect(page.locator('[data-visibility-menu]')).toBeVisible();
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await expect(page.locator('[data-visibility-menu="hide"]')).toBeVisible();
    for (const camera of fixture.cameras) {
      await page.keyboard.press('ArrowDown');
      expect(await focusedNow(page, `visibility menu, ${camera.name}`)).not.toBeNull();
    }
  });

  test('arranging: the bar, each tile, its buttons and the size picker', async ({ page }) => {
    await open(page);
    await page.keyboard.press('a');
    await expect(page.locator('[data-arrange-bar]')).toBeVisible();
    await tabThrough(page, 'arranging', { least: 14 });
    // Two columns: tiles have sizes, and one can be framed.
    await press(page, '[data-arrange-bar] button:nth-of-type(3)');
    await press(page, '[data-size]');
    await expect(page.locator('[data-span-picker]')).toBeVisible();
    await tabThrough(page, 'size picker', { least: 2, most: 14 });
  });

  test('a phone’s tabs along the bottom', async ({ page }) => {
    await open(page);
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.locator('nav.tabbar')).toBeVisible();
    const names = (await tabThrough(page, 'a phone', { least: 6 })).map((each) => each.name);
    expect(names.filter((name) => /^a\. “(Cameras|Events|Settings)/.test(name))).toHaveLength(3);
  });

  test('the sheet over a screen whose sign-in ended keeps Option+Tab', async ({ page }) => {
    await open(page);
    // Its own sign-in: the others share theirs.
    await page.context().addCookies([await fixture.sessionCookie()]);
    await page.reload();
    await expect(page.locator('a.tile')).toHaveCount(2);
    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', `/devices/${principal}`);
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(sheet).toBeVisible({ timeout: 20_000 });
    for (let press = 0; press < 4; press++) {
      await page.keyboard.press('Alt+Tab');
      expect(await sheet.evaluate((element) => element.contains(document.activeElement)), `Option+Tab ${press + 1}`).toBe(true);
    }
    await tabThrough(page, 'signed out', { least: 1 });
  });

  test('the sign-in card and its other steps', async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await useLoopbackApp(page.context(), fixture.origin);
    await page.goto(fixture.origin + '/');
    await expect(page.getByRole('heading', { name: 'Sign in to this server' })).toBeVisible();
    await page.getByLabel('Email', { exact: true }).fill('owner@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture long password');
    await tabThrough(page, 'sign in', { least: 6 });
    await page.getByRole('button', { name: 'Forgot password?' }).click();
    await page.mouse.move(2, 2);
    await tabThrough(page, 'forgot password');
    await page.reload();
    await page.getByRole('button', { name: 'Use an invitation code' }).click();
    await page.mouse.move(2, 2);
    await tabThrough(page, 'invitation code');
  });

  test('a finger’s tap leaves nothing lit', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: browser.browserType().name() === 'chromium',
      viewport: { width: 390, height: 844 }, reducedMotion: 'reduce' });
    const page = await context.newPage();
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.goto(fixture.origin + '/settings/device');
    const chip = page.locator('.nf-chip').first();
    const look = () => chip.evaluate((element) => { const style = getComputedStyle(element); return [style.backgroundColor, style.backgroundImage]; });
    await expect(chip).toHaveAttribute('aria-pressed', 'true');
    const chosen = await look();
    await chip.tap();
    await expect(chip).toHaveAttribute('aria-pressed', 'false');
    await chip.tap();
    await expect(chip).toHaveAttribute('aria-pressed', 'true');
    // A pointer that can't hover never gets the hovered look; WebKit here says it can hover whatever it is told.
    if (!(await page.evaluate(() => matchMedia('(hover: hover)').matches))) expect(await look()).toEqual(chosen);
    else expect(browser.browserType().name()).toBe('webkit');
    expect(await chip.evaluate((element) => element.matches(':focus-visible'))).toBe(false);
    await context.close();
  });

  test('in Windows’ high contrast mode, which has no backgrounds, the system’s outline marks it', async ({ page, browserName }) => {
    test.skip(browserName !== 'chromium', 'WebKit has no such mode');
    await open(page, '/');
    await page.emulateMedia({ forcedColors: 'active' });
    const outline = (selector: string) => page.locator(selector).first().evaluate((element) => { const style = getComputedStyle(element); return [style.outlineStyle, style.outlineWidth]; });
    await press(page, 'a.settings-link');
    await expect(page.locator('[data-settings-page]')).toBeVisible();
    await page.keyboard.press('Tab');
    expect(await page.evaluate(() => getComputedStyle(document.activeElement!).outlineStyle)).toBe('solid');
    await page.goto(fixture.origin + '/settings/device');
    // A segment's radio button is invisible, so its label has the outline.
    await page.keyboard.press('Shift');
    await page.locator('.nf-seg-option input:checked').first().focus();
    expect(await outline('.nf-seg-option:has(input:checked)')).toEqual(['solid', '2px']);
    await page.evaluate(() => (document.activeElement as HTMLElement).blur());
    expect((await outline('.nf-seg-option:has(input:checked)'))[0]).toBe('none');
  });
});
