import { expect, test, type Page } from '@playwright/test';
import type { OwnName, OwnNameCheck } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The spywake.me name of one's own in Settings → Server, against the fixture server with the answers about names
// mocked: no real name, certificate or subscription is touched.

const row = (page: Page, id: string) => page.locator(`[data-settings-row="${id}"]`);
const dialog = (page: Page, name: string) => page.locator(`[data-settings-dialog="${name}"]`);
const AUTOMATIC = 'https://abcdefgh23.spywake.me:8443/';

test('chooses a name by keyboard, asks once after a pause, and gives the name up', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.setViewportSize({ width: 375, height: 760 });
    let own: OwnName = { offered: true, version: 1, kept: [], unreachable: false };
    const asked: string[] = [];
    await page.route('**/v0/plus', (route) => route.fulfill({ json: {
      offered: true, required: true, active: true, status: 'active', key_ending: 'ABCD', version: 1,
    } }));
    await page.route('**/v0/remote-access', (route) => route.fulfill({ json: {
      enabled: true, url: AUTOMATIC, version: 1, certificate: 'ready', cleanup_pending: false,
    } }));
    await page.route('**/v0/own-name/check', (route) => {
      const { name } = route.request().postDataJSON() as { name: string };
      asked.push(name);
      const answer: OwnNameCheck = name === 'granite' ? { name, result: 'taken' } : { name, result: 'free' };
      return route.fulfill({ json: answer });
    });
    await page.route('**/v0/own-name', (route) => {
      const request = route.request();
      if (request.method() !== 'GET') expect(request.headers()['if-match']).toBe(`"${own.version}"`);
      if (request.method() === 'PUT') {
        const { name } = request.postDataJSON() as { name: string };
        own = { ...own, version: 2, name, state: 'certificate' };
      } else if (request.method() === 'DELETE') {
        own = { offered: true, version: 3, kept: [{ name: own.name!, until_us: (Date.now() + 90 * 86_400_000) * 1_000 }], unreachable: false };
      }
      return route.fulfill({ json: own });
    });

    await page.goto(`${fixture.origin}/settings/server`);
    await row(page, 'own-name').getByRole('button', { name: 'Choose…' }).press('Enter');
    const sheet = dialog(page, 'own-name');
    const field = sheet.getByLabel('Name');
    const answer = sheet.locator('[data-own-answer]');
    await expect(field).toBeFocused();
    await expect(sheet).toContainText('The name is public');
    await field.pressSequentially('granite', { delay: 20 });
    await expect(answer).toHaveAttribute('data-own-answer', 'taken');
    await field.press('Enter');
    expect(own.name).toBeUndefined();
    await field.pressSequentially('-Harbor', { delay: 20 });
    await expect(answer).toContainText('granite-harbor.spywake.me is free.');
    expect(asked, 'one question for each pause, in lower case').toEqual(['granite', 'granite-harbor']);
    await field.press('Enter');
    await expect(sheet).toHaveCount(0);
    await expect(row(page, 'own-name')).toContainText('granite-harbor.spywake.me');
    await expect(row(page, 'own-name')).toContainText('Getting a certificate');
    await expect(row(page, 'spywake-address')).toContainText('Automatic address');
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'nothing wider than the phone').toBe(true);

    await row(page, 'own-name-change').getByRole('button', { name: 'Give Up…' }).click();
    await expect(dialog(page, 'give-up-name')).toContainText('kept for you for 90 days');
    await dialog(page, 'give-up-name').getByRole('button', { name: 'Give Up', exact: true }).click();
    await expect(row(page, 'own-name-kept').getByRole('button', { name: 'Take back granite-harbor.spywake.me…' })).toBeVisible();
    await expect(row(page, 'spywake-address')).toContainText('Server address');
  } finally {
    await fixture.close();
  }
});
