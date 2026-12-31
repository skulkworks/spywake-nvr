import { readFile } from 'node:fs/promises';
import { expect, test } from '@playwright/test';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import type { Info, Item_for_Camera, Item_for_Health } from '../../src/lib/sw/api';
import type { LiveStats } from '../../src/lib/sw/live-engine';
import { RecorderFixture, until, useLoopbackApp } from './fixture';

test('Viewing locks the style and format controls until its save is answered', async ({ page, context }, info) => {
  const fixture = await RecorderFixture.start(1, 'h264');
  let release!: () => void;
  let requested = false;
  const held = new Promise<void>((resolve) => { release = resolve; });
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') return route.continue();
      requested = true;
      await held;
      await route.continue();
    });
    await page.setViewportSize({ width: 1440, height: 1200 });
    await page.goto(fixture.origin + '/settings/viewing');
    const editor = page.locator('[data-settings-group="camera-text"]');
    const date = editor.getByRole('textbox', { name: /^Date pattern/ });
    const weight = editor.getByRole('combobox', { name: 'Weight', exact: true });
    await date.fill('MMM d, yyyy');
    await editor.getByRole('button', { name: 'Save', exact: true }).click();
    await expect.poll(() => requested).toBe(true);
    await expect(date).toBeDisabled({ timeout: 2_000 });
    await expect(weight).toBeDisabled();
    await expect(editor.getByRole('combobox', { name: 'Time pattern preset' })).toBeDisabled();
    release();
    await expect(editor.getByRole('status')).toHaveText('Saved.');
    await expect(date).toBeEnabled();
    const preview = editor.locator('[data-still-canvas]');
    await editor.getByText('No recent picture').or(preview).scrollIntoViewIfNeeded();
    await expect(preview).toBeVisible({ timeout: 20_000 });
    await editor.screenshot({ path: info.outputPath('viewing-text-editor.png') });
  } finally {
    release();
    await fixture.close();
  }
});

test('camera text defaults, draft preview, save and clear', async ({ page, context, browserName }, info) => {
  test.skip(browserName !== 'chromium', 'Use the Chrome fixture for canvas and screenshot evidence');
  test.setTimeout(120_000);
  const fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    const [{ id, name }] = fixture.cameras;
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    const parked: [number, number, number, number] = [0.5, 0.35, 0.17, 0.23];
    await fixture.scriptAnalysis([{ from_us: now, to_us: now + 120_000_000, from: parked, to: parked }]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(fixture.origin + '/camera/' + id);
    await expect.poll(() => page.evaluate(() =>
      (window as Window & { swCameraPicture?: () => { stats: LiveStats | null } }).swCameraPicture?.().stats?.boxes?.drawn ?? 0),
    { timeout: 30_000 }).toBeGreaterThan(0);
    await page.screenshot({ path: info.outputPath('camera-text-and-boxes.png') });

    const { config } = fixture.cameras[0];
    const cameraPath = '/cameras/' + id;
    const put = async (next: typeof config) => {
      const { etag } = await fixture.api<Item_for_Camera>('GET', cameraPath);
      await fixture.api('PUT', cameraPath, next, { 'If-Match': etag! });
    };
    const captureRows = [{ enabled: true, template: 'Capture {time} {stream} {resolution} {rec}', anchor: 'top_left', margin_pct: 2 }] as const;
    await put({ ...config, text_overlays: [...captureRows] });
    // Parked tracks keep their boxes between recorded samples. Seek well past the 30 s parking threshold.
    const at = now + 40_000_000;
    const timezone = await until(async () => {
      const { now_us, timezone } = (await fixture.api<Info>('GET', '/info')).value;
      if (now_us > at + 2_000_000) return timezone;
    }, 55_000);
    await page.goto(fixture.origin + '/camera/' + id + '?t=' + at + '&panel=1');
    const screen = page.locator('[data-camera-screen]');
    const paused = async () => {
      await expect(screen).toHaveAttribute('data-playback', 'paused', { timeout: 20_000 });
      await expect(screen).toHaveAttribute('data-picture-kind', 'recorded');
      return Number(await screen.getAttribute('data-picture-us'));
    };
    const stamp = (pts: number) => new Intl.DateTimeFormat('en-GB', {
      timeZone: timezone, hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
    }).format(new Date(pts / 1000));
    const pts = await paused();
    await expect.poll(() => page.evaluate(async () => {
      const probe = await (window as Window & { swCameraProbe?: (kind: 'recorded') => Promise<BoxProbe | null> }).swCameraProbe?.('recorded');
      return probe?.boxes.length ?? 0;
    }), { timeout: 10_000 }).toBeGreaterThan(0);
    const worker = page.workers().find((worker) => worker.url().includes('/media-worker-'))!;
    type SnapshotProbe = typeof self & { snapshotText: string[][] };
    await worker.evaluate(() => {
      const snapshots: string[][] = [];
      (self as SnapshotProbe).snapshotText = snapshots;
      const textByCanvas = new WeakMap<OffscreenCanvas, string[]>();
      const fillText = OffscreenCanvasRenderingContext2D.prototype.fillText;
      OffscreenCanvasRenderingContext2D.prototype.fillText = function (text, ...args) {
        if (text.startsWith('Capture ')) textByCanvas.set(this.canvas, [text]);
        if (text === '●') textByCanvas.get(this.canvas)?.push(text);
        return fillText.call(this, text, ...args);
      };
      const convertToBlob = OffscreenCanvas.prototype.convertToBlob;
      OffscreenCanvas.prototype.convertToBlob = function (options) {
        if (options?.type === 'image/png') snapshots.push(textByCanvas.get(this) ?? []);
        return convertToBlob.call(this, options);
      };
    });
    const samples = () => worker.evaluate(() => (self as SnapshotProbe).snapshotText);
    const shot = async (pts: number, boxes: boolean, text: boolean, stream: 'Main' | 'Sub', size: [number, number]) => {
      await page.evaluate(([boxes, text]) => {
        localStorage.setItem('sw.device.snapshotBoxes', String(boxes));
        localStorage.setItem('sw.device.snapshotCameraText', String(text));
        window.dispatchEvent(new StorageEvent('storage', { key: 'sw.device.snapshotBoxes' }));
      }, [boxes, text]);
      const count = (await samples()).length;
      const [download] = await Promise.all([page.waitForEvent('download', { timeout: 15_000 }), page.locator('[data-snapshot]').click()]);
      expect(download.suggestedFilename()).toMatch(new RegExp('^' + name + ' '));
      expect(download.suggestedFilename()).toContain(stamp(pts).replaceAll(':', '-'));
      const image = await readFile(await download.path());
      expect([image.readUInt32BE(16), image.readUInt32BE(20)]).toEqual(size);
      expect((await samples())[count]).toEqual(text ? [`Capture ${stamp(pts)} ${stream} ${size.join('×')} `, '●'] : []);
      return image;
    };
    const images: Buffer[] = [];
    for (const [boxes, text] of [[false, false], [false, true], [true, false], [true, true]]) {
      images.push(await shot(pts, boxes, text, 'Main', [3840, 2160]));
      await expect(screen).toHaveAttribute('data-picture-us', String(pts));
    }
    for (const [index, image] of images.entries()) {
      expect(images.slice(index + 1).every((other) => !image.equals(other)), `snapshot variant ${index}`).toBe(true);
    }

    // Leave a sub-only interval and seek into it with the same player still holding the main picture.
    await put({ ...config, text_overlays: [...captureRows], settings: { ...config.settings,
      main: config.settings.main.map((setting) => setting.key === 'mode' ? { ...setting, value: 'off' } : setting) } });
    const ended = await until(async () => {
      const { value } = await fixture.api<Item_for_Health>('GET', cameraPath + '/health');
      if (value.value.streams.main.recording === false) return (await fixture.api<Info>('GET', '/info')).value.now_us;
    });
    const target = ended + 3_000_000;
    await until(async () => {
      if ((await fixture.api<Info>('GET', '/info')).value.now_us > target + 7_000_000) return true;
    }, 15_000);
    await expect(screen).toHaveAttribute('data-picture-us', String(pts));
    await shot(pts, false, true, 'Main', [3840, 2160]);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen).toHaveAttribute('data-view-span-us', '300000000');
    const track = page.locator('[data-camera-dock] .sw-gestures');
    const bounds = (await track.boundingBox())!;
    const span = Number(await screen.getAttribute('data-view-span-us'));
    const playhead = Number(await screen.getAttribute('data-playhead-us'));
    const x = bounds.x + bounds.width * 0.75, y = bounds.y + bounds.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + (playhead - target) * bounds.width / span, y, { steps: 12 });
    await page.waitForTimeout(150);
    await page.mouse.up();
    await expect(screen).not.toHaveAttribute('data-picture-us', String(pts), { timeout: 20_000 });
    const subPts = await paused();
    expect(Math.abs(subPts - target)).toBeLessThan(1_500_000);
    await shot(subPts, false, true, 'Sub', [640, 360]);

    await put({ ...config, text_overlays: [
      { ...captureRows[0], template: '{name}' },
      { ...captureRows[0], template: '{time}', anchor: 'top_right' },
    ] });
    await page.setViewportSize({ width: 1440, height: 1200 });
    await page.goto(fixture.origin + '/settings/cameras/' + id);
    const editor = page.locator('[data-settings-group="camera-text"]');
    const rows = editor.locator('[data-text-row]');
    await expect(rows).toHaveCount(2);
    await expect(rows.nth(0)).toContainText(name);
    await expect(rows.nth(1)).toContainText(/\d\d:\d\d:\d\d/);
    await expect(editor.locator('[data-still-canvas]')).toBeVisible({ timeout: 20_000 });
    await editor.screenshot({ path: info.outputPath('camera-text-editor.png') });

    const sheet = page.locator('[data-settings-dialog="camera-text"]');
    await rows.nth(0).getByRole('button', { name: /^Edit / }).click();
    const preview = sheet.locator('[data-still-canvas]');
    const pixels = () => preview.evaluate((canvas: HTMLCanvasElement) => canvas.toDataURL());
    const before = await pixels();
    await sheet.getByRole('textbox', { name: 'Text' }).fill('Door ');
    await sheet.getByRole('button', { name: 'Main or Sub' }).click();
    await expect(sheet.getByRole('textbox', { name: 'Text' })).toHaveValue('Door {stream}');
    await expect.poll(pixels).not.toBe(before);
    await sheet.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(sheet).toHaveCount(0);
    await page.reload();
    await expect(rows.nth(0)).toContainText(/Door (Main|Sub)/);
    for (const left of [1, 0]) {
      await rows.nth(0).getByRole('button', { name: /^Edit / }).click();
      await sheet.getByRole('button', { name: 'Remove', exact: true }).click();
      await expect(rows).toHaveCount(left);
    }
    await page.reload();
    await expect(editor.getByText('No text is shown.')).toBeVisible();
    await expect(editor.getByRole('button', { name: 'Use Default Text' })).toBeVisible();
  } finally {
    await fixture.close();
  }
});
