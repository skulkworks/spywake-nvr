import { expect, test, type Page, type Worker } from '@playwright/test';
import type { Item_for_Camera } from '../../src/lib/sw/api';
import { RecorderFixture, until, useLoopbackApp } from './fixture';

type TextPaintProbe = typeof self & { cameraNameX?: number };

async function watchCameraName(page: Page, name: string): Promise<Worker> {
  const worker = await until(async () =>
    page.workers().find((worker) => worker.url().includes('/media-worker-')));
  await worker.evaluate((name) => {
    const paint = OffscreenCanvasRenderingContext2D.prototype.fillText;
    OffscreenCanvasRenderingContext2D.prototype.fillText = function (text, x, ...args) {
      if (text === name) (self as TextPaintProbe).cameraNameX = this.getTransform().a * x / this.canvas.width;
      paint.call(this, text, x, ...args);
    };
  }, name);
  return worker;
}

test('Viewing defaults move live text and cameras can keep or discard their own rows', async ({ page, context }, info) => {
  const fixture = await RecorderFixture.start(2, 'h264');
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    const [following, own] = fixture.cameras;
    const settings = (id: string) => fixture.origin + '/settings/cameras/' + id;
    const editor = page.locator('[data-settings-group="camera-text"]');
    const rows = editor.locator('[data-text-row]');
    const first = rows.first();
    const edit = editor.getByRole('button', { name: 'Use Custom Text' });
    const reset = editor.getByRole('button', { name: 'Use Default Text' });
    const sheet = page.locator('[data-settings-dialog="camera-text"]');
    const save = sheet.getByRole('button', { name: 'Save', exact: true });
    /** Opens the first text and presses a place on the small picture. */
    const place = async (name: string) => {
      await first.getByRole('button', { name: /^Edit / }).click();
      await sheet.getByRole('radio', { name, exact: true }).check({ force: true });
    };
    const screenshot = async (name: string) => {
      await editor.locator('[data-still-canvas]').scrollIntoViewIfNeeded();
      await expect(editor.locator('[data-still-canvas]')).toBeVisible({ timeout: 20_000 });
      await editor.screenshot({ path: info.outputPath(name) });
    };
    await page.setViewportSize({ width: 1440, height: 1200 });
    await page.goto(settings(own.id));
    await expect(editor.locator('[data-settings-row="camera-text"]').getByText('Default text', { exact: true })).toBeVisible();
    await expect(first).toContainText('Top left');
    await expect(first.getByRole('button')).toHaveCount(0);
    await screenshot('camera-uses-viewing-defaults.png');
    await edit.click();
    await expect(editor.locator('[data-settings-row="camera-text"]').getByText('Custom text', { exact: true })).toBeVisible();
    // The camera changed elsewhere while its sheet was open: nothing is overwritten, and the sheet says so.
    await place('Bottom left');
    const camera = await fixture.api<Item_for_Camera>('GET', '/cameras/' + own.id);
    await fixture.api('PUT', '/cameras/' + own.id, { ...own.config, name: own.name, text_overlays: camera.value.value.text_overlays!.map((row) => ({ ...row, margin_pct: 3 })) },
      { 'If-Match': camera.etag! });
    await save.click();
    await expect(sheet.getByRole('status')).toContainText('Someone changed these settings at the same time.');
    await sheet.getByRole('button', { name: 'Cancel', exact: true }).click();
    await expect(first).toContainText('Top left');
    await expect(reset).toBeVisible();

    const liveA = await context.newPage();
    const liveB = await context.newPage();
    await liveA.goto(fixture.origin + '/camera/' + following.id);
    const a = await watchCameraName(liveA, following.name);
    await liveA.bringToFront();
    const x = (worker: Worker) => worker.evaluate(() => (self as TextPaintProbe).cameraNameX ?? -1);
    await expect.poll(() => x(a), { timeout: 20_000 }).toBeGreaterThanOrEqual(0);
    await expect.poll(() => x(a)).toBeLessThan(0.2);
    await liveB.goto(fixture.origin + '/camera/' + own.id);
    await liveB.bringToFront();
    const b = await watchCameraName(liveB, own.name);
    await expect.poll(() => x(b), { timeout: 20_000 }).toBeGreaterThanOrEqual(0);
    await expect.poll(() => x(b)).toBeLessThan(0.2);

    await page.bringToFront();
    await page.goto(fixture.origin + '/settings/viewing');
    await expect(page.locator('[data-settings-group="cameras-text"] .row', { hasText: own.name })).toContainText('Custom text');
    await place('Middle right');
    await save.click();
    await expect(sheet).toHaveCount(0);
    await expect(first).toContainText('Middle right');
    await liveA.bringToFront();
    await expect.poll(() => x(a), { timeout: 20_000 }).toBeGreaterThan(0.7);
    await liveB.bringToFront();
    await b.evaluate(() => { delete (self as TextPaintProbe).cameraNameX; });
    await expect.poll(() => x(b), { timeout: 20_000 }).toBeGreaterThanOrEqual(0);
    await expect.poll(() => x(b)).toBeLessThan(0.2);
    await page.bringToFront();
    await screenshot('viewing-camera-text.png');

    await page.goto(settings(own.id));
    await expect(first).toContainText('Top left');
    await screenshot('camera-own-text.png');
    await reset.click();
    const dialog = page.getByRole('dialog', { name: `Use the default text for ${own.name}?` });
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    await expect(first).toContainText('Top left');
    await reset.click();
    await dialog.getByRole('button', { name: 'Use Default Text' }).click();
    await expect(editor.locator('[data-settings-row="camera-text"]').getByText('Default text', { exact: true })).toBeVisible();
    await expect(first).toContainText('Middle right');
    await liveB.bringToFront();
    await expect.poll(() => x(b), { timeout: 20_000 }).toBeGreaterThan(0.7);
  } finally {
    await fixture.close();
  }
});
