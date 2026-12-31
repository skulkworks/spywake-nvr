import { expect, test, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// A backup key and a storage key are typed in this spec: no trace is kept.
test.use({ trace: 'off' });

// Settings → Backup, online storage, against the fixture server: a test that fails
// goes no further, Cancel at the key leaves nothing behind, the key has to be copied or saved, and the place is there after.
// Only what the storage answers is made up: there is none to try.

const dialog = (page: Page) => page.locator('[data-settings-dialog="backup-store"]');

test('online storage is set up once it works and the backup key was saved', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    let answer: object = { can_add: false, can_read: false, can_delete: false, lock: 'none', can_lift_lock: false, error: 'auth' };
    await page.route('**/v0/backup-places/*/test', (route) => {
      expect(route.request().postDataJSON()).toMatchObject({ settings: { bucket: 'copies', access_key_id: 'id' }, secret_access_key: 'made-up' });
      return route.fulfill({ json: answer });
    });
    await page.goto(`${fixture.origin}/settings/backup`);
    const fill = async () => {
      await page.locator('[data-store-add]').click();
      await page.locator('[data-store-company]').selectOption('other');
      await page.locator('[data-store-address]').fill('http://127.0.0.1:9');
      await page.locator('[data-store-bucket]').fill('copies');
      await page.locator('[data-store-key-id]').fill('id');
      await page.locator('[data-store-key]').fill('made-up');
      await page.locator('[data-store-next]').click();
    };
    await fill();
    await expect(dialog(page).locator('[data-row-line]')).toContainText('refused the key');
    await expect(page.locator('[data-store-next]')).toHaveText('Test');

    answer = { can_add: true, can_read: true, can_delete: true, lock: 'none', can_lift_lock: false, lock_refusal: 'InvalidRequest', upload_bps: 21_000_000 };
    await page.locator('[data-store-next]').click();
    await expect(page.locator('[data-store-line="slow"]').first()).toContainText('Copies wouldn’t be locked');
    await page.locator('[data-store-next]').click();
    await expect(page.locator('[data-backup-key]')).toContainText('AGE-SECRET-KEY-PQ-1');
    const first = await page.locator('[data-backup-key]').innerText();
    await page.locator('[data-backup-key-step]').getByRole('button', { name: 'Cancel' }).click();
    await expect(page.locator('[data-store-add]')).toBeVisible();

    await fill();
    await page.locator('[data-store-next]').click();
    const shown = await page.locator('[data-backup-key]').innerText();
    expect(shown).not.toBe(first);
    await expect(page.locator('[data-key-confirm]')).toBeDisabled();
    await page.locator('[data-key-save]').click();
    await page.locator('[data-key-confirm]').click();
    await expect(dialog(page)).toHaveCount(0);
    const places = page.locator('[data-settings-group="backup-places"]');
    await expect(places).toContainText('copies · only your key opens them');
    await expect(places).toContainText('can’t reach the storage', { timeout: 20_000 });
    await expect(page.locator('[data-place-limit]')).toHaveValue('10');
    await expect(page.locator('[data-key-new]')).toHaveText('Make a New Key…');
  } finally {
    await fixture.close();
  }
});
