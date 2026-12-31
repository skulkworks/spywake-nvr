import type { ChildProcess } from 'node:child_process';
import { once } from 'node:events';
import { expect, test } from '@playwright/test';
import { addFakeCamera } from './fake-camera';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { routeSampleStills } from './sample-stills';

test('the text a camera adds to its video: read, read again, turned off, already off, and only in the camera’s own settings', async ({ context, page }, info) => {
  const fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
  const fakes: ChildProcess[] = [];
  try {
    const id = await addFakeCamera(fixture, fakes, 'Fixture yard', undefined, ['--clock-only']);
    await addFakeCamera(fixture, fakes, 'Fixture ONVIF', undefined, ['--onvif-only']);
    await useLoopbackApp(context, fixture.origin);
    await routeSampleStills(context, {}, 'yard-4x3');
    await context.addCookies([await fixture.sessionCookie()]);
    let previews = 0;
    let applies = 0;
    await page.route('**/v0/video-plans', async (route) => {
      if (++previews === 1) {
        await route.fulfill({ status: 503, headers: { 'Retry-After': '1' }, json: { code: 'unavailable', message: 'Unavailable' } });
      } else {
        await route.continue();
      }
    });
    await page.route('**/v0/video-plans/*/apply', async (route) => {
      applies++;
      await route.continue();
    });
    await page.setViewportSize({ width: 1360, height: 1000 });
    await page.goto(fixture.origin + '/settings/cameras/' + id);
    const action = page.getByRole('button', { name: 'Turn Off…' });
    await action.scrollIntoViewIfNeeded();
    await page.screenshot({ path: info.outputPath('camera-text-action.png') });
    await action.click();
    const sheet = page.getByRole('dialog', { name: 'Turn off the text Fixture yard adds to its video' });
    await expect(sheet.getByText('Its settings couldn’t be read.')).toBeVisible();
    await sheet.getByRole('button', { name: 'Read Fixture yard again' }).click();
    await expect(sheet.getByText('Adds its clock. If it adds its name too')).toBeVisible();
    expect(applies).toBe(0);
    await sheet.screenshot({ path: info.outputPath('camera-text-confirmation.png') });
    await sheet.getByRole('button', { name: 'Turn Off', exact: true }).click();
    await expect(sheet.getByText('Turned off. If it adds')).toBeVisible({ timeout: 30_000 });
    expect(applies).toBe(1);
    await sheet.getByRole('button', { name: 'Close', exact: true }).last().click();
    // Every camera from Viewing: one is off already, one can't be changed from here.
    await page.goto(fixture.origin + '/settings/viewing');
    await page.getByRole('button', { name: 'Turn Off on All Cameras…' }).click();
    const all = page.getByRole('dialog', { name: 'Turn off the text cameras add to their video' });
    await expect(all.locator('li', { hasText: 'Fixture yard' })).toContainText('Already off.', { timeout: 30_000 });
    const manual = all.locator('li', { hasText: 'Fixture ONVIF' });
    await expect(manual).toContainText('Can’t be changed from here');
    await expect(manual.getByRole('link', { name: 'Fixture ONVIF’s web page' })).toHaveAttribute('href', /^http:\/\/127\.0\.0\.1:\d+\/$/);
    await expect(all.getByRole('button', { name: /^Turn Off/ })).toHaveCount(0);
    expect(applies).toBe(1);
  } finally {
    await fixture.close();
    await Promise.all(fakes.map(async (fake) => {
      if (fake.exitCode === null && fake.signalCode === null) {
        const closed = once(fake, 'exit');
        fake.kill('SIGTERM');
        await closed;
      }
    }));
  }
});
