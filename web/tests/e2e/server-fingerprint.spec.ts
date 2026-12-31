import { expect, test } from '@playwright/test';
import { connect } from 'node:tls';
import { RecorderFixture, useLoopbackApp } from './fixture';

test('Server settings shows the fingerprint of the direct TLS certificate', async ({ browserName, context, page }, testInfo) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const fixture = await RecorderFixture.start(0);
  try {
    const origin = new URL(fixture.origin);
    const fingerprint = await new Promise<string>((resolve, reject) => {
      const socket = connect({ host: '127.0.0.1', port: Number(origin.port), rejectUnauthorized: false });
      socket.once('error', reject);
      socket.once('secureConnect', () => {
        resolve(socket.getPeerCertificate().fingerprint256);
        socket.end();
      });
    });
    expect(fingerprint).toMatch(/^(?:[0-9A-F]{2}:){31}[0-9A-F]{2}$/);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.goto(`${fixture.origin}/settings/server`);
    const certificate = page.locator('[data-settings-row="certificate-fingerprint"]');
    const detail = certificate.locator('.label .val');
    const copy = certificate.locator('.control').getByRole('button', { name: 'Copy fingerprint' });
    await expect(detail).toHaveText(fingerprint);
    expect(await detail.evaluate((element) => {
      const range = document.createRange();
      range.selectNodeContents(element);
      return range.getClientRects().length;
    })).toBeGreaterThan(1);
    await expect(copy).toBeVisible();
    const bounds = await copy.boundingBox();
    expect(bounds).not.toBeNull();
    if (bounds) {
      expect(bounds.x).toBeGreaterThanOrEqual(0);
      expect(bounds.x + bounds.width).toBeLessThanOrEqual(390);
    }
    await certificate.screenshot({ path: testInfo.outputPath('server-fingerprint-phone.png') });
    if (browserName === 'chromium') {
      await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: fixture.origin });
    }
    await copy.click();
    await expect(certificate.getByRole('button', { name: 'Copied' })).toBeVisible();
    if (browserName === 'chromium') expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(fingerprint);
  } finally {
    await fixture.close();
  }
});
