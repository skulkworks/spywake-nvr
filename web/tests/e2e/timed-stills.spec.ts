import { mkdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { AnalysisSettings, Item_for_AnalysisSettings, Item_for_Camera, Item_for_Profiles_for_Array_of_ReadSetting as Item_for_Profiles, Item_for_Template, Status } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, routeSampleStills, sampleStill, standInPicture } from './sample-stills';

// Full-size timed stills on a timer: recording settings row (camera, preset, defaults, main-only), copy to
// other cameras, Storage space cap (?fields=timed_stills, 10 GB minimum) and totals, per-camera /status figures
// (skipped only above zero), and full-size stills in a gap on the camera screen (preview kept until loaded, 404/503
// fallback, one fetch at a time, cancelled fetch on playhead move, no fetch while playing, chip time when >= 1 s
// from playhead). Screenshots for the owner (only with SW_TIMED_STILLS_SHOTS=1, Chrome only) use illustrated sample
// scenes and generated stills only: never a camera's video.

const S = 1_000_000;
const GB = 1_000_000_000;

type TestWindow = Window & {
  __cspViolations?: string[];
  swCameraPicture?: () => { stats: { drawn: number } | null };
  swCameraTimeline?: () => {
    daysLoaded: number;
    runsInView: number;
    inFlight: number;
    status: string;
    view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number };
    playback: { kind: string; gap: { atUs: number; nextUs: number | null; playing: boolean; startUs?: number; endUs?: number; id?: number } | null };
    stills: { inFlight: number; gap: { stopAtUs: number | null; shown: number | null } } | null;
    timedStills: { fetched: number[]; hits: number; aborted: number; inFlight: number; mostInFlight: number; pictureUs: number | null } | null;
  };
};

const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));

async function watch(page: Page, allowed: readonly RegExp[] = []) {
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as TestWindow).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() === 'error' && !allowed.some((pattern) => pattern.test(text))) errors.push(`console: ${text} (${message.location().url})`);
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0 });
    expect(errors, where).toEqual([]);
  };
}

async function pickPopup(page: Page, name: string, value: string) {
  await page.locator(`[data-popup="${name}"] [data-popup-button]`).click();
  await page.locator(`[data-popup="${name}"] [role="option"][data-value="${value}"]`).click();
}

async function clock(page: Page, us: number) {
  return page.evaluate(async (at) => {
    const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
    return new Intl.DateTimeFormat('en-GB', { timeZone: info.timezone, hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })
      .format(new Date(Math.floor(at / 1000)));
  }, us);
}

test.describe('full-size timed stills in Settings', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camA: string;
  let camB: string;

  test.beforeAll(async () => {
    test.setTimeout(180_000);
    fixture = await RecorderFixture.start(2, 'mixed', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camA = fixture.cameras[0].id;
    camB = fixture.cameras[1].id;
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function resetPolicy() {
    const def = await fixture.api<Item_for_Profiles>('GET', '/defaults');
    const cleanMain = def.value.value.main.filter((s) => s.key !== 'timed_stills');
    await fixture.api('PUT', '/defaults', { main: cleanMain, sub: def.value.value.sub }, { 'If-Match': `"${def.value.version}"` });
    for (const id of [camA, camB]) {
      const cam = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
      const c = cam.value.value;
      await fixture.api('PUT', `/cameras/${id}`, {
        name: c.name, enabled: c.enabled, state: c.state, endpoints: c.endpoints,
        credential_id: c.credential_id, management: c.management, template_id: null,
        settings: { main: c.settings.main.filter((s) => s.key !== 'timed_stills'), sub: c.settings.sub },
      }, { 'If-Match': `"${cam.value.version}"` });
    }
  }

  test('hides Full-size stills on Recording and Storage without stills.timed capability, and never sends timed_stills_max_bytes', async ({ context, page }) => {
    const check = await watch(page);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.route(CAMERA_PICTURE, async (route) => route.fulfill(standInPicture(await sampleStill(context, 'yard'))));
    await page.route('**/v0/info', async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { capabilities: string[] };
      body.capabilities = body.capabilities.filter((cap) => cap !== 'stills.timed');
      await route.fulfill({ response, json: body });
    });

    await page.goto(`${fixture.origin}/settings/cameras/${camA}`);
    await expect(page.locator('[data-settings-row="record"]')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-settings-row="timed-stills"]')).toHaveCount(0);

    await page.goto(`${fixture.origin}/settings/recording`);
    await expect(page.locator('[data-settings-row="record"]')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-settings-row="timed-stills"]')).toHaveCount(0);

    await page.goto(`${fixture.origin}/settings/storage`);
    await expect(page.locator('[data-settings-row="stills-cap"]')).toBeVisible({ timeout: 15_000 });
    await expect(page.locator('[data-settings-row="timed-stills-cap"]')).toHaveCount(0);

    // Writing the preview cap without stills.timed never asks for timed_stills and never sends timed_stills_max_bytes.
    let putUrl = '';
    let putBody: Record<string, unknown> | null = null;
    page.on('request', (request) => {
      if (request.method() === 'PUT' && new URL(request.url()).pathname === '/v0/analysis') {
        putUrl = request.url();
        putBody = JSON.parse(request.postData() ?? '{}') as Record<string, unknown>;
      }
    });
    const capSelect = page.locator('[data-stills-cap]');
    const before = await capSelect.inputValue();
    const next = before === String(50 * GB) ? String(20 * GB) : String(50 * GB);
    await capSelect.selectOption(next);
    await expect.poll(() => putUrl).toContain('/v0/analysis');
    expect(new URL(putUrl).searchParams.get('fields') ?? '').not.toContain('timed_stills');
    expect(putBody).not.toHaveProperty('timed_stills_max_bytes');
    await check('without capability');
  });

  test('edits Full-size stills on defaults, preset and camera (main stream only) with sources, Use default, estimates, figures and copy', async ({ context, page }) => {
    const check = await watch(page);
    await resetPolicy();
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.route(CAMERA_PICTURE, async (route) => route.fulfill(standInPicture(await sampleStill(context, 'carport-person'))));

    // Create a preset for testing template inheritance.
    const presetId = randomUUID();
    await fixture.api('PUT', `/templates/${presetId}`, { name: 'Porch preset', settings: { main: [], sub: [] } }, { 'If-None-Match': '*' });

    try {
      // 1. Defaults page: row present, defaults to Off, writes every_s 60 on main only.
      await page.goto(`${fixture.origin}/settings/recording`);
      const defRow = page.locator('[data-settings-row="timed-stills"]');
      await expect(defRow).toBeVisible({ timeout: 15_000 });
      await expect(defRow.locator('[data-popup-button]')).toContainText('Off');

      const defPut = page.waitForRequest((req) => req.method() === 'PUT' && new URL(req.url()).pathname === '/v0/defaults');
      await pickPopup(page, 'timed-stills', '60');
      const defBody = JSON.parse((await defPut).postData() ?? '{}') as { main: { key: string; value: unknown }[]; sub: { key: string }[] };
      expect(defBody.main.find((s) => s.key === 'timed_stills')?.value).toEqual({ every_s: 60 });
      expect(defBody.sub.find((s) => s.key === 'timed_stills')).toBeUndefined();
      await expect(defRow).toContainText('About 432 MB a day for each camera; real scenes vary.');

      // Per-stream page: shown on Main stream, NOT shown on Sub stream.
      await page.goto(`${fixture.origin}/settings/recording/streams`);
      await expect(page.locator('[data-settings-group="main-stream"] [data-settings-row="main-timed-stills"]')).toBeVisible({ timeout: 15_000 });
      await expect(page.locator('[data-settings-group="sub-stream"] [data-settings-row="sub-timed-stills"]')).toHaveCount(0);

      // 2. Preset page: inherits Default (Every 60 seconds), sets Every 30 seconds on main only.
      await page.goto(`${fixture.origin}/settings/recording/presets/${presetId}`);
      const presetRow = page.locator('[data-settings-row="timed-stills"]');
      await expect(presetRow).toBeVisible({ timeout: 15_000 });
      await expect(presetRow.locator('[data-source="default"]')).toHaveText('Default');
      await expect(presetRow.locator('[data-popup-button]')).toContainText('Every 60 seconds');

      const presetPut = page.waitForRequest((req) => req.method() === 'PUT' && new URL(req.url()).pathname === `/v0/templates/${presetId}`);
      await pickPopup(page, 'timed-stills', '30');
      const presetBody = JSON.parse((await presetPut).postData() ?? '{}') as { settings: { main: { key: string; value: unknown }[]; sub: { key: string }[] } };
      expect(presetBody.settings.main.find((s) => s.key === 'timed_stills')?.value).toEqual({ every_s: 30 });
      expect(presetBody.settings.sub.find((s) => s.key === 'timed_stills')).toBeUndefined();
      await expect(presetRow.locator('[data-source="own"]')).toHaveText('Set in this preset');
      await expect(presetRow).toContainText('About 864 MB a day for each camera; real scenes vary.');

      // Assign camA to the preset, and supply /status.timed_stills with count, bytes, newest_us and skipped.
      const camAItem = await fixture.api<Item_for_Camera>('GET', `/cameras/${camA}`);
      const cA = camAItem.value.value;
      await fixture.api('PUT', `/cameras/${camA}`, {
        name: cA.name, enabled: cA.enabled, state: cA.state, endpoints: cA.endpoints,
        credential_id: cA.credential_id, management: cA.management, template_id: presetId,
        settings: cA.settings,
      }, { 'If-Match': `"${camAItem.value.version}"` });

      let skipped = 0;
      await page.route('**/v0/status', async (route) => {
        const response = await route.fetch();
        const body = (await response.json()) as Status;
        body.timed_stills = [
          { camera_id: camA, count: 120, bytes: 6_000_000, newest_us: Date.now() * 1000 - 30 * S, skipped },
          { camera_id: camB, count: 30, bytes: 9_000_000, newest_us: Date.now() * 1000 - 60 * S, skipped: 0 },
        ];
        await route.fulfill({ response, json: body });
      });

      // 3. Camera page: inherits From Porch preset (Every 30 seconds), shows figures without skipped when skipped === 0.
      await page.goto(`${fixture.origin}/settings/cameras/${camA}`);
      const camRow = page.locator('[data-settings-row="timed-stills"]');
      await expect(camRow).toBeVisible({ timeout: 15_000 });
      await expect(camRow.locator('[data-source="preset"]')).toHaveText('From Porch preset');
      await expect(camRow.locator('[data-popup-button]')).toContainText('Every 30 seconds');
      await expect(camRow.locator('[data-timed-stills-stored]')).toContainText('120 stills · 6 MB · newest');
      await expect(camRow.locator('[data-timed-stills-skipped]')).toHaveCount(0);

      // With skipped > 0, shows the plain skipped line.
      skipped = 12;
      await page.reload();
      await expect(camRow.locator('[data-timed-stills-skipped]')).toHaveText('12 stills skipped', { timeout: 15_000 });

      // Set Every 10 seconds on camA (Own value, measured from camA's 50 KB mean: 432 MB a day), then test Copy to camB.
      const camPut10 = page.waitForRequest((req) => req.method() === 'PUT' && new URL(req.url()).pathname === `/v0/cameras/${camA}`);
      await pickPopup(page, 'timed-stills', '10');
      const camBody10 = JSON.parse((await camPut10).postData() ?? '{}') as { settings: { main: { key: string; value: unknown }[]; sub: { key: string }[] } };
      expect(camBody10.settings.main.find((s) => s.key === 'timed_stills')?.value).toEqual({ every_s: 10 });
      expect(camBody10.settings.sub.find((s) => s.key === 'timed_stills')).toBeUndefined();
      await expect(camRow.locator('[data-source="own"]')).toHaveText('Own value');
      await expect(camRow).toContainText('About 432 MB a day, from this camera’s stills.');

      // Defaults and preset rows estimate from all cameras together (150 stills, 15 MB -> 100 KB mean).
      await page.goto(`${fixture.origin}/settings/recording`);
      await expect(page.locator('[data-settings-row="timed-stills"]')).toContainText('About 144 MB a day for each camera, from the stills kept so far.', { timeout: 15_000 });
      await page.goto(`${fixture.origin}/settings/recording/presets/${presetId}`);
      await expect(page.locator('[data-settings-row="timed-stills"]')).toContainText('About 288 MB a day for each camera, from the stills kept so far.', { timeout: 15_000 });
      await page.goto(`${fixture.origin}/settings/cameras/${camA}`);
      await expect(camRow).toBeVisible({ timeout: 15_000 });

      // Copy Recording to camB and verify camB receives timed_stills = 10 s.
      await page.locator('[data-copy-open]').click();
      await page.locator('[data-copy-section="retention"]').uncheck();
      await page.locator(`[data-copy-target="${camB}"] input`).check();
      await page.locator('[data-copy-confirm]').click();
      await expect(page.locator('[data-copy-done]')).toContainText('Copied to 1 camera', { timeout: 15_000 });
      const copiedB = await fixture.api<Item_for_Camera>('GET', `/cameras/${camB}`);
      expect(copiedB.value.value.settings.main.find((s) => s.key === 'timed_stills')?.value).toEqual({ every_s: 10 });

      // Explicit Off writes every_s: 0.
      const camPut0 = page.waitForRequest((req) => req.method() === 'PUT' && new URL(req.url()).pathname === `/v0/cameras/${camA}`);
      await pickPopup(page, 'timed-stills', '0');
      const camBody0 = JSON.parse((await camPut0).postData() ?? '{}') as { settings: { main: { key: string; value: unknown }[] } };
      expect(camBody0.settings.main.find((s) => s.key === 'timed_stills')?.value).toEqual({ every_s: 0 });
      await expect(camRow.locator('[data-popup-button]')).toContainText('Off');

      // Use default restores From Porch preset (Every 30 seconds).
      await camRow.locator('[data-use-default="timed-stills"]').click();
      await expect(camRow.locator('[data-source="preset"]')).toHaveText('From Porch preset', { timeout: 10_000 });
      await expect(camRow.locator('[data-popup-button]')).toContainText('Every 30 seconds');
    } finally {
      await resetPolicy();
      const tpl = await fixture.api<Item_for_Template>('GET', `/templates/${presetId}`);
      await fixture.api('DELETE', `/templates/${presetId}`, undefined, { 'If-Match': `"${tpl.value.version}"` }).catch(() => {});
    }
    await check('recording settings');
  });

  test('edits Full-size stills cap on Storage with AmountSheet (10 GB minimum), ?fields=timed_stills, and shows totals', async ({ context, page }) => {
    const check = await watch(page);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.route('**/v0/status', async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as Status;
      body.timed_stills = [
        { camera_id: camA, count: 120, bytes: 6_000_000, newest_us: Date.now() * 1000 - 30 * S, skipped: 0 },
        { camera_id: camB, count: 30, bytes: 1_500_000, newest_us: Date.now() * 1000 - 60 * S, skipped: 0 },
      ];
      await route.fulfill({ response, json: body });
    });

    await page.goto(`${fixture.origin}/settings/storage`);
    const row = page.locator('[data-settings-row="timed-stills-cap"]');
    await expect(row).toBeVisible({ timeout: 15_000 });
    await expect(row.locator('[data-timed-stills-cap]')).toHaveText('100 GB');
    await expect(row.locator('[data-timed-stills-totals]')).toHaveText('150 stills · 7.5 MB');

    await row.locator('[data-timed-stills-cap-edit]').click();
    const amountInput = page.locator('[data-amount]');
    await expect(amountInput).toBeVisible();
    await expect(amountInput).toHaveValue('100');

    // Below 10 GB minimum: Set is disabled and minimum hint shows.
    await amountInput.fill('5');
    await expect(page.locator('[data-amount-min]')).toHaveText('Minimum is 10 GB.');
    await expect(page.locator('[data-amount-set]')).toBeDisabled();

    // Valid value (e.g. 50 GB): writes PUT /analysis with ?fields=timed_stills and timed_stills_max_bytes.
    await amountInput.fill('50');
    await expect(page.locator('[data-amount-set]')).toBeEnabled();
    const putRes = page.waitForResponse((res) => res.request().method() === 'PUT' && new URL(res.url()).pathname === '/v0/analysis');
    await page.locator('[data-amount-set]').click();
    const res = await putRes;
    expect(res.status()).toBe(200);
    const req = res.request();
    const fields = (new URL(req.url()).searchParams.get('fields') ?? '').split(',');
    expect(fields).toContain('timed_stills');
    expect((JSON.parse(req.postData() ?? '{}') as AnalysisSettings).timed_stills_max_bytes).toBe(50 * GB);
    await expect(row.locator('[data-timed-stills-cap]')).toHaveText('50 GB', { timeout: 10_000 });

    // Verify stored on server, then restore to 100 GB.
    const stored = await fixture.api<Item_for_AnalysisSettings>('GET', '/analysis');
    expect(stored.value.value.timed_stills_max_bytes).toBe(50 * GB);
    await row.locator('[data-timed-stills-cap-edit]').click();
    await page.locator('[data-amount]').fill('100');
    const restoreRes = page.waitForResponse((r) => r.request().method() === 'PUT' && new URL(r.url()).pathname === '/v0/analysis');
    await page.locator('[data-amount-set]').click();
    expect((await restoreRes).status()).toBe(200);
    await expect(row.locator('[data-timed-stills-cap]')).toHaveText('100 GB', { timeout: 10_000 });
    await check('storage cap');
  });

  test('saves Recording and Storage screenshots (dark theme, desktop and phone)', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_TIMED_STILLS_SHOTS || browserName !== 'chromium', 'Only with SW_TIMED_STILLS_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    const dir = join(process.env.TMPDIR || tmpdir(), 'j23b-shots');
    await mkdir(dir, { recursive: true });
    await resetPolicy();
    await useLoopbackApp(context, fixture.origin);
    await routeSampleStills(context, { [camA]: 'carport-person', [camB]: 'yard' }, 'porch');
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});

    // Turn on Every 10 seconds on camA and supply representative /status.timed_stills figures.
    const camAItem = await fixture.api<Item_for_Camera>('GET', `/cameras/${camA}`);
    const cA = camAItem.value.value;
    await fixture.api('PUT', `/cameras/${camA}`, {
      name: cA.name, enabled: cA.enabled, state: cA.state, endpoints: cA.endpoints,
      credential_id: cA.credential_id, management: cA.management, template_id: null,
      settings: { main: [...cA.settings.main.filter((s) => s.key !== 'timed_stills'), { key: 'timed_stills', value: { every_s: 10 } }], sub: cA.settings.sub },
    }, { 'If-Match': `"${camAItem.value.version}"` });

    await page.route('**/v0/status', async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as Status;
      body.timed_stills = [
        { camera_id: camA, count: 4320, bytes: 155_000_000, newest_us: Date.now() * 1000 - 20 * S, skipped: 2 },
        { camera_id: camB, count: 1440, bytes: 52_000_000, newest_us: Date.now() * 1000 - 40 * S, skipped: 0 },
      ];
      await route.fulfill({ response, json: body });
    });

    try {
      await page.emulateMedia({ colorScheme: 'dark' });
      // Desktop camera Recording group.
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/cameras/${camA}`);
      await expect(page.locator('[data-settings-row="timed-stills"] [data-timed-stills-stored]')).toBeVisible({ timeout: 15_000 });
      await page.locator('[data-settings-group="recording"]').scrollIntoViewIfNeeded();
      await page.screenshot({ path: join(dir, 'recording-desktop.png') });

      // Phone camera Recording group.
      await page.setViewportSize({ width: 390, height: 844 });
      await page.locator('[data-settings-group="recording"]').scrollIntoViewIfNeeded();
      await page.screenshot({ path: join(dir, 'recording-phone.png') });

      // Desktop Storage page with Full-size stills cap and totals.
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/storage`);
      await expect(page.locator('[data-settings-row="timed-stills-cap"] [data-timed-stills-totals]')).toBeVisible({ timeout: 15_000 });
      await page.locator('[data-settings-group="images"]').scrollIntoViewIfNeeded();
      await page.screenshot({ path: join(dir, 'storage-desktop.png') });
    } finally {
      await resetPolicy();
    }
  });
});

test.describe('full-size timed stills on the camera screen in a gap', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  const gap = { fromUs: 0, toUs: 0 };
  let previewStills: number[] = [];

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    fixture = await RecorderFixture.start(1, 'mixed', false, false, false, { analysis: true, timedStills: false });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    await sleep(15_000);
    await fixture.setRecordingMode(0, 'off');
    gap.fromUs = Date.now() * 1_000;
    await sleep(100_000);
    gap.toUs = Date.now() * 1_000;
    await fixture.setRecordingMode(0, 'continuous');
    const listed = await fixture.api<{ times_us: number[] }>('GET', `/cameras/${id}/pictures?start_us=${gap.fromUs + 4 * S}&end_us=${gap.toUs - 4 * S}`);
    previewStills = listed.value.times_us;
    expect(previewStills.length, 'the server stored preview stills during the gap').toBeGreaterThanOrEqual(4);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  const screen = (page: Page) => page.locator('[data-camera-screen]');
  const track = (page: Page) => page.locator('[data-camera-dock] .sw-gestures');
  const readout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;

  async function dragTo(page: Page, targetUs: number, up: boolean) {
    const t = await readout(page);
    const dx = ((t.view.playheadUs - targetUs) * t.view.widthPx) / t.view.spanUs;
    const box = (await track(page).boundingBox())!;
    const x = box.x + box.width * (dx > 0 ? 0.15 : 0.85);
    const y = box.y + box.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    for (let i = 1; i <= 12; i++) await page.mouse.move(x + (dx * i) / 12, y);
    await page.waitForTimeout(150);
    if (up) await page.mouse.up();
    return { x: x + dx, y };
  }

  async function openCamera(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
    await expect.poll(async () => {
      const t = await readout(page);
      return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
    }, { timeout: 20_000 }).toBe(true);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * 60 * S));
    await page.locator('main[data-screen]').focus();
  }

  test('shows full-size still in a gap, keeps preview until loaded, shows chip time when >= 1 s off, falls back on 404/503, cancels on move, and never fetches while playing', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    const fullPng = await sampleStill(context, 'carport-person');
    let mode: 'hold' | '404' | '503' | 'exact' = 'hold';
    let releaseHold: (() => void) | null = null;
    const nearestCalls: { t: number; aborted: boolean }[] = [];

    const check = await watch(page, [
      /status of 404 \(Not Found\)/,
      /status of 503 \(Service Unavailable\)/,
      /stills\/nearest/,
    ]);

    await page.route(/\/v0\/cameras\/[^/]+\/stills\?/, async (route) => {
      await route.fulfill({ json: { items: [{ time_us: previewStills[1], width: 1280, height: 720 }], next_cursor: null } });
    });

    await page.route(/\/v0\/cameras\/[^/]+\/stills\/nearest\?/, async (route) => {
      const t = Number(new URL(route.request().url()).searchParams.get('t'));
      const entry = { t, aborted: false };
      nearestCalls.push(entry);
      if (mode === '404') {
        await route.fulfill({ status: 404, json: { code: 'not_found', message: 'no timed still' } });
        return;
      }
      if (mode === '503') {
        await route.fulfill({ status: 503, json: { code: 'unavailable', message: 'images away' } });
        return;
      }
      if (mode === 'hold') {
        await new Promise<void>((resolve) => {
          releaseHold = resolve;
        });
        // Still timestamp 5 s earlier than the preview/playhead so chip adds its time.
        const stillUs = previewStills[1] - 5 * S;
        await route.fulfill({
          status: 200,
          contentType: 'image/png',
          body: fullPng,
          headers: { 'X-Still-Us': String(stillUs), 'Cache-Control': 'private, no-cache' },
        }).catch(() => { entry.aborted = true; });
        return;
      }
      // exact mode: still timestamp matches t (< 1 s difference -> no extra chip time).
      await route.fulfill({
        status: 200,
        contentType: 'image/png',
        body: fullPng,
        headers: { 'X-Still-Us': String(t), 'Cache-Control': 'private, max-age=31536000, immutable' },
      }).catch(() => { entry.aborted = true; });
    });

    await openCamera(context, page);

    // 1. Seek into the gap while full-size still fetch is held: preview stays on screen until full-size loads!
    await dragTo(page, previewStills[1] + 2 * S, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    const stillEl = page.locator('[data-gap-still]');
    await expect(stillEl).toBeVisible({ timeout: 10_000 });
    await expect(stillEl).toHaveAttribute('data-still-source', 'preview');
    await expect(page.locator('[data-still-chip]')).toHaveText(/^\s*Small still · no video here\s*$/);
    await expect.poll(() => nearestCalls.length).toBe(1);
    expect((await readout(page)).timedStills?.inFlight).toBe(1);

    // Release the full-size still: seamlessly swaps to timed still, chip adds its time (5 s from playhead).
    releaseHold!();
    releaseHold = null;
    const expectedTimedUs = previewStills[1] - 5 * S;
    await expect(stillEl).toHaveAttribute('data-still-source', 'timed', { timeout: 10_000 });
    await expect(stillEl).toHaveAttribute('data-gap-still', String(expectedTimedUs));
    await expect(page.locator('[data-still-chip]')).toContainText('Still · no video here');
    await expect(page.locator('[data-still-chip]')).not.toContainText('Small still');
    // Under the row of the camera's name, not over it.
    const [still, back] = await Promise.all(['[data-still-chip]', '.overlay .back'].map(async (each) => (await page.locator(each).boundingBox())!));
    expect(still.y).toBeGreaterThanOrEqual(back.y + back.height);
    await expect(page.locator('[data-still-chip-time]')).toHaveText(await clock(page, expectedTimedUs));
    expect((await readout(page)).timedStills?.mostInFlight).toBe(1);

    // Optional camera-gap screenshot (Chrome only, dark theme, illustrated sample scene covers the stage).
    if (process.env.SW_TIMED_STILLS_SHOTS && browserName === 'chromium') {
      const dir = join(process.env.TMPDIR || tmpdir(), 'j23b-shots');
      await mkdir(dir, { recursive: true });
      await page.emulateMedia({ colorScheme: 'dark' });
      // Clear any underlying recorded/live video canvases so only the illustrated sample still appears.
      await page.evaluate(() => {
        for (const canvas of document.querySelectorAll<HTMLCanvasElement>('[data-recorded-canvas], [data-live-canvas]')) {
          canvas.style.visibility = 'hidden';
        }
      });
      await page.screenshot({ path: join(dir, 'camera-gap-still-desktop.png') });
      await page.evaluate(() => {
        for (const canvas of document.querySelectorAll<HTMLCanvasElement>('[data-recorded-canvas], [data-live-canvas]')) {
          canvas.style.visibility = '';
        }
      });
    }

    // 2. Fallback on 404: moving to another position in the gap falls back to the preview still.
    mode = '404';
    await dragTo(page, previewStills[2] + 2 * S, true);
    await expect(stillEl).toHaveAttribute('data-still-source', 'preview', { timeout: 10_000 });
    await expect(page.locator('[data-still-chip]')).toHaveText(/^\s*Small still · no video here\s*$/);
    await expect(page.locator('[data-still-chip-time]')).toHaveCount(0);

    // 3. Fallback on 503: falls back to preview still.
    mode = '503';
    await dragTo(page, previewStills[3] + 2 * S, true);
    await expect(stillEl).toHaveAttribute('data-still-source', 'preview', { timeout: 10_000 });

    // 4. Cancelled fetch when playhead moves away while a fetch is held; at most one fetch in flight.
    mode = 'hold';
    const beforeMove = nearestCalls.length;
    await dragTo(page, previewStills[1] + 3 * S, true);
    await expect.poll(() => nearestCalls.length).toBeGreaterThan(beforeMove);
    const heldRelease = releaseHold!;
    releaseHold = null;
    mode = 'exact';
    await dragTo(page, previewStills[2] + 3 * S, true);
    await expect(stillEl).toHaveAttribute('data-still-source', 'timed', { timeout: 10_000 });
    // Exact hit (< 1 s difference): chip omits extra time!
    await expect(page.locator('[data-still-chip]')).toHaveText(/^\s*Still · no video here\s*$/);
    await expect(page.locator('[data-still-chip-time]')).toHaveCount(0);
    heldRelease();
    const stats = (await readout(page)).timedStills!;
    expect(stats.aborted).toBeGreaterThanOrEqual(1);
    expect(stats.mostInFlight).toBe(1);

    // 5. Never fetch while video is playing: press Space to play on into footage, verify zero new fetches.
    const callsBeforePlay = nearestCalls.length;
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-playback', /^(playing|following)$/, { timeout: 15_000 });
    await expect(stillEl).toHaveCount(0);
    await sleep(600);
    expect(nearestCalls.length).toBe(callsBeforePlay);

    await check('camera gap timed stills');
  });

  test('cancelling a drag or crossing onto footage clears the scrub still at once and restores the paused view', async ({ context, page }) => {
    const check = await watch(page);
    const fullPng = await sampleStill(context, 'carport-person');
    await page.route(/\/v0\/cameras\/[^/]+\/stills\?/, async (route) => {
      await route.fulfill({ json: { items: [{ time_us: previewStills[1], width: 1280, height: 720 }], next_cursor: null } });
    });
    await page.route(/\/v0\/cameras\/[^/]+\/stills\/nearest\?/, async (route) => {
      const t = Number(new URL(route.request().url()).searchParams.get('t'));
      await route.fulfill({
        status: 200,
        contentType: 'image/png',
        body: fullPng,
        headers: { 'X-Still-Us': String(t), 'Cache-Control': 'private, max-age=31536000, immutable' },
      });
    });

    await openCamera(context, page);
    const stillEl = page.locator('[data-gap-still]');
    const timedStillEl = page.locator('[data-gap-still][data-still-source="timed"]');
    const footageTime = gap.fromUs - 5 * S;
    const gapTime = previewStills[1] + 2 * S;

    const dragHoldTo = async (targetUs: number, start: { x: number; y: number } | null = null) => {
      const t = await readout(page);
      const dx = ((t.view.playheadUs - targetUs) * t.view.widthPx) / t.view.spanUs;
      const box = (await track(page).boundingBox())!;
      const x0 = start ? start.x : box.x + box.width * (dx > 0 ? 0.15 : 0.85);
      const y0 = start ? start.y : box.y + box.height / 2;
      if (!start) {
        await page.mouse.move(x0, y0);
        await page.mouse.down();
      }
      for (let i = 1; i <= 12; i++) await page.mouse.move(x0 + (dx * i) / 12, y0);
      await page.waitForTimeout(150);
      return { x: x0 + dx, y: y0 };
    };
    const cancelDrag = async () => {
      await page.evaluate(() => { window.dispatchEvent(new Event('blur')); });
      await page.mouse.up();
    };

    // Case 1: Pause on footage, drag into the gap until a full-size still draws, keep the pointer down,
    // cross back onto footage, then cancel without committing -> no timed still drawn, paused frame shown.
    await dragTo(page, footageTime, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const pausedUs = Number(await screen(page).getAttribute('data-picture-us'));
    expect(pausedUs).toBeGreaterThan(0);

    const inGap = await dragHoldTo(gapTime);
    await expect(timedStillEl).toBeVisible({ timeout: 10_000 });

    // Cross back onto footage while keeping the pointer down: timed still clears immediately.
    await dragHoldTo(footageTime, inGap);
    await expect(timedStillEl).toHaveCount(0);
    await cancelDrag();
    await expect(stillEl).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    expect(Number(await screen(page).getAttribute('data-picture-us'))).toBe(pausedUs);

    // Case 1b: Pause on footage, drag into the gap until a full-size still draws, then cancel directly in the gap.
    await dragHoldTo(gapTime);
    await expect(timedStillEl).toBeVisible({ timeout: 10_000 });
    await cancelDrag();
    await expect(stillEl).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');

    // Case 2: Start paused in the gap (full-size still shown), drag onto footage (clears immediately), then cancel ->
    // paused gap's full-size still is restored.
    await dragTo(page, gapTime, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect(timedStillEl).toBeVisible({ timeout: 10_000 });
    await dragHoldTo(footageTime);
    await expect(timedStillEl).toHaveCount(0);
    await cancelDrag();
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap');
    await expect(timedStillEl).toBeVisible({ timeout: 10_000 });

    await check('drag cancel and footage handoff');
  });

  test('asks list once on an empty gap with zero nearest 404s, and still serves stored stills when timed_stills is Off', async ({ context, page }) => {
    // 1. Known-empty camera (fixture has timed_stills Off and 0 stored stills): long drag through the gap makes
    //    one list request (limit=1), zero nearest requests, and zero console errors/404s.
    const check = await watch(page);
    const listUrls: string[] = [];
    const nearestUrls: string[] = [];
    page.on('request', (req) => {
      const url = req.url();
      if (/\/v0\/cameras\/[^/]+\/stills\?/.test(url)) listUrls.push(url);
      if (/\/v0\/cameras\/[^/]+\/stills\/nearest\?/.test(url)) nearestUrls.push(url);
    });
    await openCamera(context, page);
    // Pause on footage first (never fetches timed stills while live video is playing), then drag across the gap.
    await dragTo(page, gap.fromUs - 5 * S, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    const held = await dragTo(page, previewStills[0] + 2 * S, false);
    const t0 = await readout(page);
    const pxPerS = (t0.view.widthPx / t0.view.spanUs) * S;
    for (let i = 1; i <= 6; i++) {
      await page.mouse.move(held.x - i * 5 * pxPerS, held.y);
      await page.waitForTimeout(40);
    }
    await expect.poll(() => listUrls.length, { timeout: 10_000 }).toBe(1);
    expect(listUrls).toHaveLength(1);
    expect(new URL(listUrls[0]).searchParams.get('limit')).toBe('1');
    expect(nearestUrls).toEqual([]);
    await page.mouse.up();
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect(page.locator('[data-gap-still]')).toHaveAttribute('data-still-source', 'preview', { timeout: 10_000 });
    expect(nearestUrls).toEqual([]);
    await check('known-empty gap makes zero nearest 404s');

    // 2. Camera with timed_stills Off (as on the fixture) but stills stored in the gap still shows the full-size still.
    const other = await context.newPage();
    const otherCheck = await watch(other);
    const fullPng = await sampleStill(context, 'carport-person');
    await other.route(/\/v0\/cameras\/[^/]+\/stills\?/, async (route) => {
      await route.fulfill({ json: { items: [{ time_us: previewStills[1], width: 1280, height: 720 }], next_cursor: null } });
    });
    await other.route(/\/v0\/cameras\/[^/]+\/stills\/nearest\?/, async (route) => {
      const t = Number(new URL(route.request().url()).searchParams.get('t'));
      await route.fulfill({
        status: 200,
        contentType: 'image/png',
        body: fullPng,
        headers: { 'X-Still-Us': String(t), 'Cache-Control': 'private, max-age=31536000, immutable' },
      });
    });
    await openCamera(context, other);
    await dragTo(other, previewStills[1] + 2 * S, true);
    await expect(screen(other)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect(other.locator('[data-gap-still]')).toHaveAttribute('data-still-source', 'timed', { timeout: 10_000 });
    await otherCheck('Off camera with stored stills');
    await other.close();
  });

  test('with preview stills unavailable, keeps the first full-size still drawn while the next gap target is loading', async ({ context, page }) => {
    const check = await watch(page);
    const fullPng = await sampleStill(context, 'carport-person');
    // Disable preview stills by returning empty /pictures so only full-size timed stills exist.
    await page.route(/\/v0\/cameras\/[^/]+\/pictures\?/, async (route) => {
      await route.fulfill({ json: { times_us: [] } });
    });
    await page.route(/\/v0\/cameras\/[^/]+\/stills\?/, async (route) => {
      await route.fulfill({ json: { items: [{ time_us: previewStills[1], width: 1280, height: 720 }], next_cursor: null } });
    });
    let holdSecond = false;
    const heldReleases: Array<() => void> = [];
    await page.route(/\/v0\/cameras\/[^/]+\/stills\/nearest\?/, async (route) => {
      const t = Number(new URL(route.request().url()).searchParams.get('t'));
      if (holdSecond) {
        await new Promise<void>((resolve) => { heldReleases.push(resolve); });
      }
      await route.fulfill({
        status: 200,
        contentType: 'image/png',
        body: fullPng,
        headers: { 'X-Still-Us': String(t), 'Cache-Control': 'private, max-age=31536000, immutable' },
      }).catch(() => {});
    });

    await openCamera(context, page);
    const stillEl = page.locator('[data-gap-still]');
    await dragTo(page, previewStills[1] + 2 * S, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect(stillEl).toHaveAttribute('data-still-source', 'timed', { timeout: 10_000 });
    const firstUs = await stillEl.getAttribute('data-gap-still');
    expect(firstUs).toBeTruthy();

    // Move to a second gap target with its response held: the first full-size still stays drawn until the second arrives.
    holdSecond = true;
    await dragTo(page, previewStills[2] + 2 * S, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect.poll(() => heldReleases.length, { timeout: 10_000 }).toBeGreaterThanOrEqual(1);
    await expect(stillEl).toBeVisible();
    await expect(stillEl).toHaveAttribute('data-still-source', 'timed');
    await expect(stillEl).toHaveAttribute('data-gap-still', firstUs!);

    // Release the second response: the second still replaces the first.
    holdSecond = false;
    while (heldReleases.length) heldReleases.shift()!();
    await expect(stillEl).not.toHaveAttribute('data-gap-still', firstUs!, { timeout: 10_000 });
    await expect(stillEl).toHaveAttribute('data-still-source', 'timed');
    await check('keep full-size still while loading next');
  });
});
