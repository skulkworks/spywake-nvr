import { expect, test, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The Events screen's kept filters on the way back from the sign-in page. The recorder allows five
// redemptions a minute per address, and each sign-in uses some, so these tests have a recorder of their own (no
// cameras) apart from the events browser's.
let fixture: RecorderFixture;

test.beforeEach(async ({ context }) => {
  fixture = await RecorderFixture.start(0);
  await useLoopbackApp(context, fixture.origin);
});

test.afterEach(async () => {
  await fixture?.close();
});

const query = (page: Page) => new URL(page.url()).searchParams;

  test('coming back through the sign-in page, a page opened on a bare /events opens with the kept filters', async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${fixture.origin}/`);
    await expect(page).toHaveURL(`${fixture.origin}/sign-in`);
    await page.evaluate(() => localStorage.setItem('sw.device.eventsClasses', '["person"]'));
    await page.goto(`${fixture.origin}/events`);
    await expect(page).toHaveURL(`${fixture.origin}/sign-in?next=%2Fevents`);
    await page.getByRole('button', { name: 'Use an invitation code' }).click();
    await page.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await page.getByRole('button', { name: 'Sign in' }).click();
    await expect.poll(() => query(page).get('classes'), { timeout: 15_000 }).toBe('person');
    expect(new URL(page.url()).pathname).toBe('/events');
  });

  test('signing in again from a Back entry keeps its place: the kept filters do not narrow it', async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${fixture.origin}/`);
    await expect(page).toHaveURL(`${fixture.origin}/sign-in`);
    await page.evaluate(() => localStorage.setItem('sw.device.eventsClasses', '["person"]'));
    // An Events entry that holds a list's place, then the sign-in page, and Back to it while signed out.
    await page.evaluate(() => {
      history.pushState({ swEventsPlace: { principal: 'someone', key: 'k', pages: 1, scrollTop: 40 } }, '', '/events');
      history.pushState(null, '', '/sign-in');
    });
    await page.evaluate(() => history.back());
    await expect(page).toHaveURL(`${fixture.origin}/sign-in?next=%2Fevents`);
    expect(await page.evaluate(() => (history.state as { swEventsPlace?: unknown } | null)?.swEventsPlace !== undefined)).toBe(true);
    await page.getByRole('button', { name: 'Use an invitation code' }).click();
    await page.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await page.getByRole('button', { name: 'Sign in' }).click();
    await expect(page.locator('[data-events-browser]')).toBeVisible({ timeout: 15_000 });
    await page.waitForTimeout(500);
    expect(page.url()).toBe(`${fixture.origin}/events`);
  });
