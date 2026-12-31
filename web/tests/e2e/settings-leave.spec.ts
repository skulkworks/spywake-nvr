import { mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import type { Item_for_Camera, Item_for_Storage } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

let fixture: RecorderFixture;
let id: string;
let cameraPath: string;
const seconds = (page: Page) => page.locator('[data-seconds="before-event"]');
const notice = (page: Page) => page.locator('[data-settings-unsaved]');
const cameraLink = (page: Page) => page.locator(`[data-settings-camera="${id}"] [data-camera-link]`);
const stored = async () => (await fixture.api<Item_for_Camera>('GET', '/cameras/' + id)).value.value.settings.main
  .find((entry) => entry.key === 'pre_roll_us')?.value;

test.beforeEach(async ({ context, page }) => {
  fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
  id = fixture.cameras[0].id;
  cameraPath = '/settings/cameras/' + id;
  await useLoopbackApp(context, fixture.origin);
  await context.addCookies([await fixture.sessionCookie()]);
  await page.goto(fixture.origin + '/settings/cameras');
  await cameraLink(page).click();
  await expect(seconds(page)).toBeEnabled();
});

test.afterEach(async () => { await fixture?.close(); });

async function holdPut(page: Page, outcome: 'save' | 'refuse' | 'sign-out' = 'save') {
  let received!: () => void;
  const sent = new Promise<void>((resolve) => { received = resolve; });
  let ended!: () => void;
  const finished = new Promise<void>((resolve) => { ended = resolve; });
  const failed: string[] = [];
  page.on('requestfailed', (request) => {
    if (request.method() === 'PUT' && new URL(request.url()).pathname === '/v0/cameras/' + id) {
      failed.push(request.failure()?.errorText ?? 'Request failed');
    }
  });
  await page.route(fixture.origin + '/v0/cameras/' + id, async (route) => {
    if (route.request().method() !== 'PUT') return route.continue();
    try {
      received();
      await new Promise((resolve) => setTimeout(resolve, 3_000));
      if (outcome === 'sign-out') await route.continue();
      else if (outcome === 'refuse') await route.fulfill({
        status: 422, json: { code: 'invalid', message: 'Refused by the fixture route.' },
      });
      else await route.fulfill({ response: await route.fetch() });
    } finally {
      ended();
    }
  });
  return { sent, finished, failed };
}

async function typeSeconds(page: Page) {
  await seconds(page).fill('11');
}

test('a sent value survives going back to Cameras and reopening the camera', async ({ page }) => {
  const put = await holdPut(page);
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await put.sent;
  await page.locator('[data-settings-back]').click();
  await cameraLink(page).click();
  await expect(page).toHaveURL(new RegExp(cameraPath + '$'));
  await expect(seconds(page)).toHaveValue('11');
  await put.finished;
  expect(put.failed).toEqual([]);
  expect(await stored()).toBe(11_000_000);
});

test('a sent value survives stepping to the next camera and right back', async ({ page }) => {
  const put = await holdPut(page);
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await put.sent;
  await page.locator('[data-camera-step="next"]').click();
  await page.locator('[data-camera-step="prev"]').click();
  await expect(page).toHaveURL(new RegExp(cameraPath + '$'));
  await expect(seconds(page)).toHaveValue('11');
  await put.finished;
  expect(put.failed).toEqual([]);
  expect(await stored()).toBe(11_000_000);
});

test('browser Back commits a typed value while the field still has focus', async ({ page }) => {
  const put = await holdPut(page);
  await typeSeconds(page);
  await expect(seconds(page)).toBeFocused();
  await page.evaluate(() => history.back());
  await expect(page).toHaveURL(/\/settings\/cameras$/);
  await expect.poll(stored).toBe(11_000_000);
  await put.finished;
  await cameraLink(page).click();
  await expect(seconds(page)).toHaveValue('11');
  expect(put.failed).toEqual([]);
});

test('an off-page refusal appears once on returning to Settings and links to the camera', async ({ page }, info) => {
  const put = await holdPut(page, 'refuse');
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await put.sent;
  await page.locator('[data-settings-link][href="/settings/device"]').click();
  await page.evaluate(() => document.querySelector<HTMLAnchorElement>('nav.topbar-nav a[href="/"]')!.click());
  await expect(page).toHaveURL(fixture.origin + '/');
  await put.finished;
  await page.evaluate(() => document.querySelector<HTMLAnchorElement>('a.settings-link')!.click());
  await expect(notice(page)).toHaveCount(1);
  await expect(notice(page)).toContainText("Before an event for Camera 1 wasn't saved.");
  const link = notice(page).getByRole('link', { name: 'Open Camera 1' });
  await expect(link).toHaveAttribute('href', cameraPath);
  if (info.project.name === 'chrome' && process.env.SW_SETTINGS_LEAVE_SHOTS === '1') {
    const directory = join(root, 'web/test-results/shots/sw13');
    await mkdir(directory, { recursive: true });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.screenshot({ path: join(directory, 'notice-desktop.png'), animations: 'disabled' });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({ path: join(directory, 'notice-phone.png'), animations: 'disabled' });
  }
  await link.click();
  await expect(page).toHaveURL(new RegExp(cameraPath + '$'));
  await expect(seconds(page)).toBeEnabled();
  await expect(notice(page)).toHaveCount(0);
  expect(await stored()).not.toBe(11_000_000);
});

test('browser Back sends a second Keep free edit queued behind a held save', async ({ page }) => {
  await page.locator('[data-settings-link][href="/settings/storage"]').click();
  const reserve = page.locator('[data-keep-free] input').first();
  await expect(reserve).toBeEnabled();
  const location = await reserve.evaluate((input) => input.closest('[data-keep-free]')!.getAttribute('data-keep-free'));
  const url = fixture.origin + '/v0/storage/' + location;
  let release!: () => void;
  const held = new Promise<void>((done) => { release = done; });
  let first = true;
  await page.route(url, async (route) => {
    if (route.request().method() !== 'PUT') return route.continue();
    if (first) { first = false; await held; }
    await route.continue();
  });
  const sent = page.waitForRequest((request) => request.method() === 'PUT' && request.url() === url);
  try {
    await reserve.fill('22');
    await reserve.press('Enter');
    await sent;
    await reserve.fill('23');
    await expect(reserve).toBeFocused();
    await page.evaluate(() => history.back());
    await expect(page).toHaveURL(new RegExp(cameraPath + '$'));
  } finally {
    release();
  }
  await expect.poll(async () => (await fixture.api<Item_for_Storage>('GET', '/storage/' + location)).value.value.reserve_bytes).toBe(23_000_000_000);
});

async function holdMirror(page: Page) {
  let hold = false;
  const events: (() => void)[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (hold) events.push(() => ws.send(message));
      else ws.send(message);
    });
  });
  await page.reload();
  await expect(seconds(page)).toBeEnabled();
  hold = true;
  return () => {
    hold = false;
    for (const send of events.splice(0)) send();
  };
}

test('reopening waits for the saved value and uses its version', async ({ page }) => {
  const releaseMirror = await holdMirror(page);
  const first = await holdPut(page);
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await first.sent;
  await page.locator('[data-settings-link][href="/settings/device"]').click();
  await page.goBack();
  const waiting = page.getByText('Waiting for the previous change…', { exact: true });
  await expect(waiting).toBeVisible();
  await expect(page.locator('[data-settings-back]')).toBeVisible();
  await first.finished;
  await expect.poll(stored).toBe(11_000_000);
  await expect(waiting).toBeVisible();
  await expect(seconds(page)).toHaveCount(0);
  releaseMirror();
  await expect(seconds(page)).toHaveValue('11');
  const { etag } = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
  await page.unroute(fixture.origin + '/v0/cameras/' + id);
  const next = page.waitForResponse((response) => response.request().method() === 'PUT' && response.url().endsWith('/v0/cameras/' + id));
  await seconds(page).fill('12');
  await seconds(page).press('Enter');
  const answer = await next;
  expect(answer.request().headers()['if-match']).toBe(etag);
  expect(answer.ok()).toBe(true);
  expect(await stored()).toBe(12_000_000);
});

test('reopening waits at most five seconds when the mirror stays behind', async ({ page }) => {
  const old = await seconds(page).inputValue();
  await holdMirror(page);
  const first = await holdPut(page);
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await first.finished;
  await expect.poll(stored).toBe(11_000_000);
  await page.locator('[data-settings-link][href="/settings/device"]').click();
  const started = Date.now();
  await page.goBack();
  await expect(page.getByText('Waiting for the previous change…', { exact: true })).toBeVisible();
  await expect(seconds(page)).toHaveValue(old, { timeout: 7_000 });
  expect(Date.now() - started).toBeGreaterThanOrEqual(4_800);
});

test('a refusal seen in Settings is gone on the next visit', async ({ page }) => {
  const put = await holdPut(page, 'refuse');
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await put.sent;
  await page.locator('[data-settings-back]').click();
  await expect(notice(page)).toHaveCount(1);
  await page.evaluate(() => document.querySelector<HTMLAnchorElement>('nav.topbar-nav a[href="/"]')!.click());
  await expect(page).toHaveURL(fixture.origin + '/');
  await page.evaluate(() => document.querySelector<HTMLAnchorElement>('a.settings-link')!.click());
  await expect(page.locator('[data-settings-screen]')).toBeVisible();
  await expect(notice(page)).toHaveCount(0);
});

test('a camera rename uses the mirror version that arrived while its sheet was open', async ({ page }) => {
  await page.locator('[data-camera-rename]').click();
  await page.locator('[data-rename-name]').fill('Front step');
  await fixture.updateCamera(0, { enabled: false });
  const current = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
  await expect(page.locator('[data-camera-page]')).toHaveAttribute('data-state', 'disabled');
  const first = page.waitForResponse((response) => response.request().method() === 'PUT' && response.url().endsWith('/v0/cameras/' + id));
  await page.locator('[data-rename-save]').click();
  const reply = await first;
  expect(reply.request().headers()['if-match']).toBe(current.etag);
  expect(reply.ok()).toBe(true);
  const saved = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
  expect(saved.value.value).toMatchObject({ name: 'Front step', state: 'disabled' });
});

test('signing out aborts the held request and leaves the old value on the server', async ({ page }) => {
  const old = await stored();
  const put = await holdPut(page, 'sign-out');
  await typeSeconds(page);
  await seconds(page).press('Enter');
  await put.sent;
  await page.locator('[data-settings-link][href="/settings/device"]').click();
  await page.locator('[data-sign-out-here]').click();
  expect(put.failed).toEqual([]);
  await page.getByRole('dialog', { name: 'Sign out of this browser?' }).getByRole('button', { name: 'Sign Out', exact: true }).click();
  await expect.poll(() => put.failed).toHaveLength(1);
  await put.finished;
  expect(await stored()).toBe(old);
});
