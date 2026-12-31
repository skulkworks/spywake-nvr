import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page, type Request, type Route, type WebSocketRoute } from '@playwright/test';
import type { CameraOrder, EffectiveAnalysis, Info, Item_for_Camera, Item_for_CameraAnalysis, Item_for_CameraOrder, Item_for_Template, Point, PutCamera, PutZone } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, expectSampleStills, failedOnPurpose, frameRefused, routeSampleStills, standInPicture } from './sample-stills';

// Settings → Cameras and a camera's page, in Chrome and WebKit, against the
// fixture server built with its test hooks. Every context goes through useLoopbackApp before its first page, so nothing
// outside 127.0.0.1 is contacted. Nothing here saves or attaches a picture of a camera: assertions read the address,
// attributes, text, the requests the page sends and the server's answers. The screenshots (only with
// SW_CAMERA_SETTINGS_SHOTS=1) answer every picture request with an illustrated sample scene (sample-stills.ts), so no
// camera's picture is in them; the behaviour tests use a generated grey still, or let the page draw a camera's frame
// and read only its sizes, type and headers.

type TestWindow = Window & { __cspViolations?: string[] };

/** What the console says of a 401. Chrome's words for a WebSocket's, which a socket opening just then gets, have no number. */
const SIGNED_OUT = [/401/, /HTTP Authentication failed/];

const rows = (page: Page) => page.locator('[data-settings-camera]:not([data-removing])')
  .evaluateAll((items) => items.map((item) => item.getAttribute('data-settings-camera')!));
const tileIds = (page: Page) => page.locator('a.tile').evaluateAll((items) => items.map((item) => item.getAttribute('data-camera')!));
const settingsRow = (page: Page, id: string) => page.locator(`[data-settings-camera="${id}"]`);

/**
 * Content-policy violations, `<style>` elements, page errors and console errors (none expected unless `allowed`,
 * tested against the message and the message with its address, apart from a frame look refused, `frameRefused`).
 */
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
    const where = `${text} (${message.location().url})`;
    if (message.type() === 'error' && !frameRefused(text, message.location().url) && !allowed.some((pattern) => pattern.test(text) || pattern.test(where))) errors.push(`console: ${where}`);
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

/** Holds the mirror's messages to the page while `hold()` is on: the page sees no change the server makes. */
async function holdableMirror(page: Page) {
  let held = false;
  const queue: (() => void)[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (held) queue.push(() => ws.send(message));
      else ws.send(message);
    });
  });
  return {
    hold() { held = true; },
    release() {
      held = false;
      for (const send of queue.splice(0)) send();
    },
  };
}

/** Drags a camera's grip in the list until its row is above (or below) another camera's row, and lets go. */
async function dragRow(page: Page, id: string, target: string, where: 'above' | 'below') {
  const grip = page.locator(`[data-camera-grip="${id}"]`);
  await grip.scrollIntoViewIfNeeded();
  const from = (await grip.boundingBox())!;
  const to = (await settingsRow(page, target).boundingBox())!;
  const x = from.x + from.width / 2;
  await page.mouse.move(x, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(x, where === 'above' ? to.y + 4 : to.y + to.height - 4, { steps: 10 });
  await page.mouse.up();
}

/** The next `PUT /v0/camera-order` the page sends. */
const orderPut = (page: Page) => page.waitForRequest((request) => request.method() === 'PUT' && new URL(request.url()).pathname === '/v0/camera-order');

/** A plain grey PNG (16:9), for the screenshots' camera pictures. */
function greyStill(width = 320, height = 180) {
  const crcTable = Array.from({ length: 256 }, (_, n) => {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    return c >>> 0;
  });
  const crc = (bytes: Buffer) => {
    let c = 0xffffffff;
    for (const byte of bytes) c = crcTable[(c ^ byte) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const chunk = (type: string, data: Buffer) => {
    const length = Buffer.alloc(4);
    length.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const sum = Buffer.alloc(4);
    sum.writeUInt32BE(crc(body));
    return Buffer.concat([length, body, sum]);
  };
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8; // bit depth
  header[9] = 0; // greyscale
  const raw = Buffer.alloc((width + 1) * height);
  for (let y = 0; y < height; y++) raw.fill(0x5a, y * (width + 1) + 1, (y + 1) * (width + 1));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

test.describe('settings cameras', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** Camera 1, Camera 2 and Camera 3, in the order they were added (the server's first order). */
  let A: string, B: string, C: string;

  /**
   * The server takes at most five redemptions a minute from one address: every one this file makes (a cookie, or a
   * sign-in from the signed-out sheet) waits here until it fits, counted over the last minute and a little more.
   */
  const redeemedAt: number[] = [];
  async function redemption() {
    for (;;) {
      const now = Date.now();
      while (redeemedAt.length && now - redeemedAt[0] > 62_000) redeemedAt.shift();
      if (redeemedAt.length < 5) {
        redeemedAt.push(now);
        return;
      }
      await new Promise((done) => setTimeout(done, redeemedAt[0] + 62_500 - now));
    }
  }
  const cookieFor = async (user?: string) => {
    await redemption();
    return fixture.sessionCookie(user);
  };

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    // Starting the fixture redeems once, for its own admin token.
    await redemption();
    fixture = await RecorderFixture.start(3, 'h264', false, false, false, { analysis: true });
    admin = await cookieFor();
    [A, B, C] = fixture.cameras.map((camera) => camera.id);
    // The Cameras list shows stills: wait until the server reads them (they answer 503 just after it starts).
    await fixture.picturesReadable();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
  }

  const serverOrder = async () => (await fixture.api<Item_for_CameraOrder>('GET', '/camera-order')).value.value.camera_ids;
  async function setOrder(ids: readonly string[]) {
    const current = await fixture.api<Item_for_CameraOrder>('GET', '/camera-order');
    await fixture.api('PUT', '/camera-order', { camera_ids: ids }, { 'If-Match': current.etag ?? '' });
  }
  async function putCamera(id: string, change: (value: PutCamera) => PutCamera) {
    const current = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
    const { enabled: _enabled, ...value } = current.value.value as PutCamera & { enabled?: boolean };
    await fixture.api('PUT', '/cameras/' + id, change(value as PutCamera), { 'If-Match': current.etag ?? '' });
  }

  test('the list is in the server’s order; a drag sends the whole order with If-Match, and the grid follows', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    expect(await serverOrder()).toEqual([A, B, C]);

    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.getByRole('heading', { level: 1, name: 'Cameras' })).toBeVisible();
    await expect(page.locator('[data-cameras-lead]')).toContainText('Three cameras.');
    await expect.poll(() => rows(page)).toEqual([A, B, C]);
    await expect(page.locator('[data-settings-group="cameras"]')).toContainText('Drag to set the order');
    // The sidebar's count is the number of cameras.
    await expect(page.locator('nav[data-settings-nav] a[data-settings-link="cameras"]')).toContainText('3');
    await expect(settingsRow(page, A).locator('[data-state-words]')).toHaveText('Live', { timeout: 20_000 });

    // Camera 3 dragged to the top: one PUT of the whole order, against the order's version.
    const etag = (await fixture.api('GET', '/camera-order')).etag;
    const sent = orderPut(page);
    await dragRow(page, C, A, 'above');
    const put = await sent;
    expect(put.postDataJSON()).toEqual({ camera_ids: [C, A, B] });
    expect(put.headers()['if-match']).toBe(etag);
    await expect.poll(serverOrder).toEqual([C, A, B]);
    await expect.poll(() => rows(page)).toEqual([C, A, B]);
    await expect(page.locator('[data-order-line]')).toHaveCount(0);

    // ↓ on a grip moves its camera one place, and the focus stays on the grip.
    await page.locator(`[data-camera-grip="${A}"]`).focus();
    const stepped = orderPut(page);
    await page.keyboard.press('ArrowDown');
    expect((await stepped).postDataJSON()).toEqual({ camera_ids: [C, B, A] });
    await expect.poll(serverOrder).toEqual([C, B, A]);
    await expect(page.locator(`[data-camera-grip="${A}"]`)).toBeFocused();
    // With a modifier, or held down past its first press, ↑ ↓ move nothing more: no PUT, the order kept.
    let puts = 0;
    const count = (request: { url: () => string; method: () => string }) => { if (request.method() === 'PUT' && request.url().includes('/camera-order')) puts++; };
    page.on('request', count);
    for (const key of ['Alt+ArrowUp', 'Shift+ArrowUp', 'ControlOrMeta+ArrowUp']) await page.keyboard.press(key);
    await page.keyboard.down('ArrowUp');
    await page.keyboard.down('ArrowUp');
    await page.keyboard.down('ArrowUp');
    await page.keyboard.up('ArrowUp');
    // The first press of the held key moves it once: C, A, B.
    await expect.poll(serverOrder).toEqual([C, A, B]);
    await page.waitForTimeout(500);
    expect(puts).toBe(1);
    page.off('request', count);
    await setOrder([C, B, A]);
    await page.reload();
    await expect.poll(() => rows(page)).toEqual([C, B, A]);

    // The order holds after a reload, and the grid (no arrangement saved on this device) and the camera list follow it.
    await page.reload();
    await expect.poll(() => rows(page)).toEqual([C, B, A]);
    await page.goto(`${fixture.origin}/`);
    await expect.poll(() => tileIds(page)).toEqual([C, B, A]);
    await page.goto(`${fixture.origin}/camera/${B}`);
    await page.locator('[data-switcher-button]').click();
    await expect.poll(() => page.locator('[data-switcher-row]').evaluateAll((items) => items.map((item) => item.getAttribute('data-switcher-row')))).toEqual([C, B, A]);
    await policy('after the drags');
    await setOrder([A, B, C]);
  });

  test('a drag against an order changed elsewhere: 412, nothing overwritten, and the list shows the server’s order', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);

    // Another device reorders while this page hears nothing of it.
    mirror.hold();
    await setOrder([B, A, C]);
    const answers: number[] = [];
    page.on('response', (response) => {
      if (response.request().method() === 'PUT' && new URL(response.url()).pathname === '/v0/camera-order') answers.push(response.status());
    });
    const sent = orderPut(page);
    await dragRow(page, C, A, 'above');
    expect((await sent).postDataJSON()).toEqual({ camera_ids: [C, A, B] });
    await expect(page.locator('[data-order-line]')).toContainText('The order was changed on another device a moment ago, so moving Camera 3 wasn’t done.');
    expect(answers).toEqual([412]);
    expect(await serverOrder()).toEqual([B, A, C]);
    // The order the 412's read found is shown at once, before the mirror tells of it.
    await expect.poll(() => rows(page)).toEqual([B, A, C]);
    mirror.release();
    await expect.poll(() => rows(page)).toEqual([B, A, C]);
    await policy('after the 412');
    await setOrder([A, B, C]);
  });

  test('dragging within the Hidden group: the camera list’s Hidden group follows the order', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await fixture.setCameraState(A, 'hidden');
    await fixture.setCameraState(B, 'hidden');
    try {
      await page.goto(`${fixture.origin}/camera/${C}`);
      await page.locator('[data-switcher-button]').click();
      await expect(page.locator('[data-switcher-group="hidden"]')).toHaveText('Hidden from the grid');
      const listed = () => page.locator('[data-switcher-row]').evaluateAll((items) => items.map((item) => item.getAttribute('data-switcher-row')));
      await expect.poll(listed).toEqual([C, A, B]);

      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(settingsRow(page, B)).toHaveAttribute('data-state', 'hidden');
      const sent = orderPut(page);
      await dragRow(page, B, A, 'above');
      expect((await sent).postDataJSON()).toEqual({ camera_ids: [B, A, C] });
      await expect.poll(serverOrder).toEqual([B, A, C]);

      await page.goto(`${fixture.origin}/camera/${C}`);
      await page.locator('[data-switcher-button]').click();
      await expect.poll(listed).toEqual([C, B, A]);
      await policy('after the drag in the Hidden group');
    } finally {
      await fixture.setCameraState(A, 'active');
      await fixture.setCameraState(B, 'active');
      await setOrder([A, B, C]);
    }
  });

  test('a camera a viewer may not see is in no list of theirs, nor in their order', async ({ browser }) => {
    test.setTimeout(120_000);
    const viewer = randomUUID();
    await fixture.user(viewer, {
      role: 'viewer', name: 'Two cameras',
      grants: [{ camera_id: A, live: true, playback: true }, { camera_id: C, live: true, playback: true }],
    });
    await setOrder([C, B, A]);
    const context = await browser.newContext();
    try {
      const page = await context.newPage();
      await open(context, page, { width: 1440, height: 900 }, await cookieFor(viewer));
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/`);
      await expect.poll(() => tileIds(page)).toEqual([C, A]);
      const order = await page.evaluate(async () => (await fetch('/v0/camera-order')).json() as Promise<Item_for_CameraOrder>);
      expect(order.value.camera_ids).toEqual([C, A]);
      expect(await page.content()).not.toContain(B);
      // Cameras in Settings is for admins: a camera's page isn't there for a viewer.
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-camera-page]')).toHaveCount(0);
      expect(await page.content()).not.toContain(B);
      await policy('as a viewer');
    } finally {
      await context.close();
      await setOrder([A, B, C]);
    }
  });

  test('tags from the cameras’ own policies: a preset, Own recording and Own detection', async ({ context, page }) => {
    test.setTimeout(120_000);
    const preset = randomUUID();
    await fixture.api('PUT', '/templates/' + preset, { name: 'Incident main', settings: { main: [{ key: 'mode', value: 'incidents' }], sub: [] } }, { 'If-None-Match': '*' });
    await putCamera(B, (value) => ({ ...value, template_id: preset }));
    await fixture.api('PUT', `/cameras/${C}/analysis`, { schedule: 'gate' }, { 'If-None-Match': '*' }).catch(async () => {
      const current = await fixture.api('GET', `/cameras/${C}/analysis`);
      await fixture.api('PUT', `/cameras/${C}/analysis`, { schedule: 'gate' }, { 'If-Match': current.etag ?? '' });
    });
    try {
      await open(context, page);
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/settings/cameras`);
      const tags = (id: string) => settingsRow(page, id).locator('[data-camera-tag]');
      // Every fixture camera sets its own recording mode and location.
      await expect(tags(A)).toHaveText(['Own recording']);
      await expect(tags(B)).toHaveText(['Incident main', 'Own recording']);
      await expect(tags(C)).toHaveText(['Own recording', 'Own detection']);
      await policy('the tags');
    } finally {
      await putCamera(B, (value) => ({ ...value, template_id: null }));
    }
  });

  test('a camera’s page: its header, the slots to come, Rename, and the way back', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const info = (await fixture.api<Info>('GET', '/info')).value;
    await page.goto(`${fixture.origin}/settings/cameras`);
    await settingsRow(page, A).locator('[data-camera-link]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}`);
    await expect(page.getByRole('heading', { level: 1, name: 'Camera 1' })).toBeVisible();
    await expect(page.locator(`[data-camera-page="${A}"]`)).toHaveAttribute('data-state', 'active');
    await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live', { timeout: 20_000 });
    await expect(page.locator('[data-camera-sentence]')).toContainText('Active');
    await expect(page.locator('[data-open-camera]')).toHaveAttribute('href', `/camera/${A}`);
    // Recording and Camera video are built: neither group shows the later-update placeholder.
    await expect(page.locator('[data-settings-group="recording"] [data-settings-row="record"]')).toBeVisible();
    for (const slot of ['recording', 'camera-video']) {
      await expect(page.locator(`[data-settings-group="${slot}"] [data-coming-later]`)).toHaveCount(0);
    }
    // The Events group has its rows, each with its source (settings-detection.spec.ts tests them).
    await expect(page.locator('[data-settings-group="events"] [data-settings-row="detect"]')).toBeVisible();
    await expect(page.locator('[data-settings-group="events"] [data-coming-later]')).toHaveCount(0);
    // The Camera video slot is filled: its own spec (settings-camera-video) tests the group.
    await expect(page.locator('[data-settings-group="camera-video"]')).toHaveCount(info.capabilities.includes('video.configure') ? 1 : 0);
    await expect(page.locator('[data-settings-group="camera-video"] [data-coming-later]')).toHaveCount(0);
    // The Zones and masks group opens the editor: its Add buttons are there.
    await expect(page.locator('[data-add-zone]')).toHaveText('Add Zone…');
    await expect(page.locator('[data-add-mask]')).toHaveText('Add Mask…');
    await expect(page.locator('[data-stream-address="main"]')).toHaveText(fixture.cameras[0].config.endpoints.main!);

    // Rename: one field, saved against the camera's version; every list shows the new name.
    await page.locator('[data-camera-rename]').click();
    await page.locator('[data-rename-name]').fill('Front Door');
    await page.locator('[data-rename-save]').click();
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    await expect(page.getByRole('heading', { level: 1, name: 'Front Door' })).toBeVisible();
    await expect.poll(async () => ((await fixture.api<Item_for_Camera>('GET', '/cameras/' + A)).value.value as PutCamera).name).toBe('Front Door');

    // Esc goes back to the list, where the row has the new name.
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
    await expect(settingsRow(page, A).locator('[data-camera-link]')).toHaveText('Front Door');
    // An address that isn't a camera of this server says so.
    await page.goto(`${fixture.origin}/settings/cameras/${randomUUID()}`);
    await expect(page.locator('[data-camera-missing]')).toContainText('Go to the camera list');
    await policy('the camera page');
    await fixture.rename(0, 'Camera 1');
  });

  test('the Connection form: a login changed with its password left empty keeps the password; the stream stays live', async ({ context, page }) => {
    test.setTimeout(120_000);
    const login = randomUUID();
    await fixture.api('PUT', '/credentials/' + login, { name: 'Porch login', username: 'porch', password: 'stored-secret' }, { 'If-None-Match': '*' });
    await putCamera(B, (value) => ({ ...value, credential_id: login }));
    try {
      await open(context, page);
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(page.locator('[data-camera-login]')).toHaveText('Porch login (porch)');
      await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live', { timeout: 20_000 });

      await page.locator('[data-connection-edit]').click();
      await expect(page.locator('[data-connection-login]')).toHaveValue(login);
      await expect(page.locator('[data-login-password]')).toHaveValue('');
      await expect(page.locator('[data-login-password]')).toHaveAttribute('placeholder', 'Leave empty to keep it');
      await page.locator('[data-login-username]').fill('porch-2');
      const sent = page.waitForRequest((request: Request) => request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/credentials/${login}`);
      await page.locator('[data-connection-save]').click();
      const body = (await sent).postDataJSON() as Record<string, unknown>;
      // No password in the body: the server keeps the stored one (api.md, PUT /credentials).
      expect(body).toEqual({ name: 'Porch login', username: 'porch-2' });
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
      await expect(page.locator('[data-connection-saved]')).toHaveText('Saved.');
      await expect(page.locator('[data-camera-login]')).toHaveText('Porch login (porch-2)');
      await expect.poll(async () => (await fixture.api<{ value: { username: string } }>('GET', '/credentials/' + login)).value.value.username).toBe('porch-2');
      await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live');

      // The stream address changed: the camera is saved whole and the server connects again.
      await page.locator('[data-connection-edit]').click();
      const sub = fixture.cameras[0].config.endpoints.sub!;
      await page.locator('[data-connection-sub]').fill(sub);
      const camera = page.waitForRequest((request: Request) => request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/cameras/${B}`);
      await page.locator('[data-connection-save]').click();
      const put = (await camera).postDataJSON() as PutCamera;
      expect(put.endpoints.sub).toBe(sub);
      expect(put.credential_id).toBe(login);
      expect(put.state).toBe('active');
      expect('enabled' in put).toBe(false);
      await expect(page.locator('[data-stream-address="sub"]')).toHaveText(sub);
      await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live', { timeout: 20_000 });
      await policy('the connection form');
    } finally {
      await putCamera(B, (value) => ({ ...value, credential_id: null, endpoints: fixture.cameras[1].config.endpoints }));
    }
  });

  test('Camera’s Web Page link: header, Connection row and list row for management, stream-only and neither', async ({ context, page }) => {
    test.setTimeout(120_000);
    await putCamera(A, (value) => ({ ...value, management: { driver: 'onvif', url: 'https://192.0.2.31:8443/onvif/device_service?channel=1' } }));
    await putCamera(C, (value) => ({ ...value, management: null, endpoints: { main: null, sub: null } }));
    try {
      await open(context, page);
      const policy = await watch(page);
      const expectWebLink = async (locator: ReturnType<Page['locator']>, href: string) => {
        await expect(locator).toBeVisible();
        await expect(locator).toHaveText('Camera’s Web Page');
        await expect(locator).toHaveAttribute('href', href);
        await expect(locator).toHaveAttribute('target', '_blank');
        await expect(locator).toHaveAttribute('rel', 'noopener noreferrer');
      };

      // List rows: A uses its management origin, B falls back to its stream host without port, C has no link.
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(settingsRow(page, A).locator('[data-camera-web-page="list"]')).toBeVisible();
      await expectWebLink(settingsRow(page, A).locator('[data-camera-web-page="list"]'), 'https://192.0.2.31:8443/');
      await expect(settingsRow(page, A).getByRole('link', { name: 'Camera 1’s web page' })).toHaveAttribute('href', 'https://192.0.2.31:8443/');
      await expect(settingsRow(page, A).locator('.controls [data-camera-web-page]')).toHaveCount(0);

      await expectWebLink(settingsRow(page, B).locator('[data-camera-web-page="list"]'), 'http://127.0.0.1/');
      await expect(settingsRow(page, B).getByRole('link', { name: 'Camera 2’s web page' })).toHaveAttribute('href', 'http://127.0.0.1/');
      await expect(settingsRow(page, B).locator('.controls [data-camera-web-page]')).toHaveCount(0);

      await expect(settingsRow(page, C).locator('[data-camera-web-page]')).toHaveCount(0);

      // Camera A's page: header and Connection management row both carry the management origin.
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-camera-management]')).toHaveText('ONVIF · 192.0.2.31:8443');
      await expectWebLink(page.locator('[data-camera-web-page="header"]'), 'https://192.0.2.31:8443/');
      await expectWebLink(page.locator('[data-settings-row="management"] [data-camera-web-page="connection"]'), 'https://192.0.2.31:8443/');

      // Camera B's page: stream-only fallback in both header and Connection management row.
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(page.locator('[data-camera-management]')).toHaveText('Not set');
      await expectWebLink(page.locator('[data-camera-web-page="header"]'), 'http://127.0.0.1/');
      await expectWebLink(page.locator('[data-settings-row="management"] [data-camera-web-page="connection"]'), 'http://127.0.0.1/');

      // Camera C's page: neither management nor streams, so no link in header or Connection.
      await page.goto(`${fixture.origin}/settings/cameras/${C}`);
      await expect(page.locator('[data-camera-management]')).toHaveText('Not set');
      await expect(page.locator('[data-camera-web-page]')).toHaveCount(0);
      await policy('camera web page links');

      // A long management host at a narrow desktop width (sidebar still shown): the Connection link sits whole inside
      // its row, never clipped by the address beside it.
      await putCamera(A, (value) => ({ ...value, management: { driver: 'onvif', url: 'https://front-garden-north-corner-camera.example.internal:8443/onvif/device_service' } }));
      await page.setViewportSize({ width: 700, height: 900 });
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const link = page.locator('[data-settings-row="management"] [data-camera-web-page="connection"]');
      await expectWebLink(link, 'https://front-garden-north-corner-camera.example.internal:8443/');
      const row = (await page.locator('[data-settings-row="management"]').boundingBox())!;
      const linkBox = (await link.boundingBox())!;
      const value = (await page.locator('[data-camera-management]').boundingBox())!;
      expect(linkBox.x).toBeGreaterThanOrEqual(row.x);
      expect(linkBox.x + linkBox.width).toBeLessThanOrEqual(row.x + row.width);
      expect(linkBox.x + linkBox.width <= value.x || linkBox.y >= value.y + value.height || linkBox.y + linkBox.height <= value.y).toBe(true);
      expect(await link.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
    } finally {
      await putCamera(A, (value) => ({ ...value, management: null }));
      await putCamera(C, (value) => ({ ...value, endpoints: fixture.cameras[2].config.endpoints }));
    }
  });

  test('Zones and masks: the list, Delete, and an empty frame for a Disabled camera', async ({ context, page }) => {
    test.setTimeout(120_000);
    const zone = randomUUID();
    const mask = randomUUID();
    const square = [{ x: 0.1, y: 0.1 }, { x: 0.5, y: 0.1 }, { x: 0.5, y: 0.5 }, { x: 0.1, y: 0.5 }];
    await fixture.api('PUT', '/zones/' + zone, { camera_id: C, name: 'Driveway', polygon: square, classes: [0] }, { 'If-None-Match': '*' });
    await fixture.api('PUT', '/masks/' + mask, { camera_id: C, name: 'Street', polygon: square, applies_to: 'motion' }, { 'If-None-Match': '*' });
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/cameras/${C}`);
    await expect(page.locator(`[data-zone="${zone}"]`)).toContainText('Driveway');
    await expect(page.locator(`[data-mask="${mask}"]`)).toContainText('Street');
    await expect(page.locator(`[data-zone-shape="${zone}"]`)).toHaveCount(1);
    await expect(page.locator(`[data-mask-shape="${mask}"]`)).toHaveCount(1);

    // Delete asks first, then deletes against the zone's version.
    await page.locator(`[data-delete-zone="${zone}"]`).click();
    const sent = page.waitForRequest((request: Request) => request.method() === 'DELETE' && new URL(request.url()).pathname === `/v0/zones/${zone}`);
    await page.locator('[data-settings-dialog] [data-confirm]').click();
    expect((await sent).headers()['if-match']).toBe('"1"');
    await expect(page.locator(`[data-zone="${zone}"]`)).toHaveCount(0);
    await expect.poll(() => fixture.api('GET', '/zones/' + zone).then(() => 'there', () => 'gone')).toBe('gone');

    // A Disabled camera: an empty frame with its words, its mask still listed.
    await fixture.setCameraState(C, 'disabled');
    try {
      await expect(page.locator(`[data-camera-page="${C}"]`)).toHaveAttribute('data-state', 'disabled');
      await expect(page.locator('[data-zones-picture] [data-camera-still]')).toHaveAttribute('data-camera-still', 'empty');
      await expect(page.locator('[data-zones-picture] [data-still-empty]')).toHaveText('No picture while the camera is disabled.');
      await expect(page.locator(`[data-mask="${mask}"]`)).toBeVisible();
      await policy('zones and masks');
    } finally {
      await fixture.setCameraState(C, 'active');
      const current = await fixture.api('GET', '/masks/' + mask);
      await fixture.api('DELETE', '/masks/' + mask, undefined, { 'If-Match': current.etag ?? '' });
    }
  });

  test('Add Cameras… opens the discovery flow', async ({ context, page }) => {
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await page.locator('[data-add-cameras]').click();
    await expect(page.locator('[data-settings-dialog] [data-discovery]')).toBeVisible();
    await page.locator('[data-settings-dialog]').getByRole('button', { name: 'Done' }).click();
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    await policy('add cameras');
  });

  /** Requests that change something (not GET or HEAD) to these paths, as `METHOD /path`. */
  function writesTo(page: Page, paths: RegExp) {
    const seen: string[] = [];
    page.on('request', (request) => {
      const path = new URL(request.url()).pathname;
      if (request.method() !== 'GET' && request.method() !== 'HEAD' && paths.test(path)) seen.push(`${request.method()} ${path}`);
    });
    return seen;
  }
  /** Moves the app to `href` as its own links do, without loading the page again. */
  const goInApp = (page: Page, href: string) => page.evaluate((to) => {
    history.pushState(null, '', to);
    window.dispatchEvent(new PopStateEvent('popstate'));
  }, href);
  /** Ends this page's sign-in on the server; the signed-out sheet comes up. */
  async function revoke(page: Page) {
    const principal = await page.evaluate(async () => ((await (await fetch('/v0/session')).json()) as { principal_id: string }).principal_id);
    await fixture.api('DELETE', '/devices/' + principal);
    await expect(page.getByRole('dialog', { name: 'You’ve been signed out' })).toBeVisible({ timeout: 10_000 });
  }
  /** The event socket, with every frame the page received, and a switch to drop it and refuse it until let back. */
  async function droppableSocket(page: Page) {
    let blocked = false;
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (blocked) {
        ws.close();
        return;
      }
      sockets.push(ws);
      ws.connectToServer();
    });
    return {
      async drop() {
        blocked = true;
        for (const ws of sockets.splice(0)) await ws.close();
      },
      restore() { blocked = false; },
    };
  }
  /** Every frame of the event socket the page received. */
  function frames(page: Page) {
    const received: string[] = [];
    page.on('websocket', (socket) => socket.on('framereceived', (frame) => received.push(String(frame.payload))));
    return received;
  }
  async function makeLogin(name: string, username: string) {
    const id = randomUUID();
    await fixture.api('PUT', '/credentials/' + id, { name, username, password: 'stored-secret' }, { 'If-None-Match': '*' });
    return id;
  }
  async function changeLogin(id: string, value: { name: string; username: string; password?: string }) {
    const current = await fixture.api('GET', '/credentials/' + id);
    await fixture.api('PUT', '/credentials/' + id, value, { 'If-Match': current.etag ?? '' });
  }
  const loginsNamed = async (name: string) =>
    (await fixture.api<{ items: { id: string; value: { name: string } }[] }>('GET', '/credentials')).value.items.filter((item) => item.value.name === name);

  test('when the sign-in ends, the Connection sheet and its typed password go; an admin signing in again finds neither, and nothing is sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, undefined, await cookieFor());
    const policy = await watch(page, SIGNED_OUT);
    const writes = writesTo(page, /^\/v0\/(credentials|cameras)\//);
    await page.goto(`${fixture.origin}/settings/cameras/${B}`);
    await page.locator('[data-connection-edit]').click();
    await page.locator('[data-connection-login]').selectOption('new');
    await page.locator('[data-login-name]').fill('Signed-out login');
    await page.locator('[data-login-username]').fill('gone');
    await page.locator('[data-login-password]').fill('typed-secret');

    await revoke(page);
    const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
    // Behind the sheet: no Connection form, no password field, no camera page.
    await expect(page.locator('[data-connection-form]')).toHaveCount(0);
    await expect(page.locator('[data-login-password]')).toHaveCount(0);
    await expect(page.locator('[data-connection-edit]')).toHaveCount(0);

    await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation());
    await redemption();
    await sheet.getByRole('button', { name: 'Sign in' }).click();
    await expect(sheet).toHaveCount(0);
    // The camera's page again, from the start: its Edit…, and no sheet.
    await expect(page.locator('[data-connection-edit]')).toBeEnabled({ timeout: 15_000 });
    await expect(page.locator('[data-connection-form]')).toHaveCount(0);
    expect(await page.evaluate(() => [...document.querySelectorAll('input')].filter((input) => input.value === 'typed-secret').length)).toBe(0);
    await page.waitForTimeout(1_000);
    expect(writes).toEqual([]);
    expect(await loginsNamed('Signed-out login')).toEqual([]);
    await policy('signed in again');
  });

  test('the mirror delivers another order mid-drag: the preview goes, the new order shows, nothing is sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const writes = writesTo(page, /^\/v0\/camera-order$/);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);
    try {
      const grip = page.locator(`[data-camera-grip="${C}"]`);
      const from = (await grip.boundingBox())!;
      const top = (await settingsRow(page, A).boundingBox())!;
      await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
      await page.mouse.down();
      await page.mouse.move(from.x + from.width / 2, top.y + 4, { steps: 10 });
      await expect.poll(() => rows(page)).toEqual([C, A, B]);
      // Another device's order arrives while the finger is still down.
      await setOrder([B, A, C]);
      await expect(page.locator('[data-order-line]')).toContainText('changed on another device during the drag, so Camera 3 wasn’t moved');
      await expect.poll(() => rows(page)).toEqual([B, A, C]);
      await page.mouse.up();
      await page.waitForTimeout(1_000);
      expect(writes).toEqual([]);
      expect(await serverOrder()).toEqual([B, A, C]);
      await expect.poll(() => rows(page)).toEqual([B, A, C]);
      await policy('after the stale drag');
    } finally {
      await setOrder([A, B, C]);
    }
  });

  test('a camera added mid-drag makes the drag stale: nothing is sent, and the new camera is listed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const writes = writesTo(page, /^\/v0\/camera-order$/);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);
    let added: string | null = null;
    try {
      const grip = page.locator(`[data-camera-grip="${A}"]`);
      const from = (await grip.boundingBox())!;
      const bottom = (await settingsRow(page, C).boundingBox())!;
      await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
      await page.mouse.down();
      await page.mouse.move(from.x + from.width / 2, bottom.y + bottom.height - 4, { steps: 10 });
      await expect.poll(() => rows(page)).toEqual([B, C, A]);
      added = (await fixture.addCamera('Camera 4', { main: fixture.cameras[0].config.endpoints.main!, sub: fixture.cameras[0].config.endpoints.sub! }, 'off')).id;
      await expect(page.locator('[data-order-line]')).toContainText('wasn’t moved', { timeout: 10_000 });
      await expect.poll(() => rows(page)).toEqual([A, B, C, added]);
      await page.mouse.up();
      await page.waitForTimeout(1_000);
      expect(writes).toEqual([]);
      await policy('after the add mid-drag');
    } finally {
      if (added) await fixture.removeCamera(fixture.cameras.findIndex((camera) => camera.id === added));
      await expect.poll(() => rows(page), { timeout: 15_000 }).toEqual([A, B, C]);
    }
  });

  test('a saved login changed elsewhere before Save is reviewed, never overwritten', async ({ context, page }) => {
    test.setTimeout(120_000);
    const login = await makeLogin('Gate login', 'gate');
    await putCamera(B, (value) => ({ ...value, credential_id: login }));
    try {
      await open(context, page);
      const policy = await watch(page);
      const received = frames(page);
      const writes = writesTo(page, /^\/v0\/(credentials|cameras)\//);
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(page.locator('[data-camera-login]')).toHaveText('Gate login (gate)');

      // Only a password typed; the user name changes on another device: nothing is sent, and the review shows it.
      await page.locator('[data-connection-edit]').click();
      await page.locator('[data-login-password]').fill('typed-secret');
      await changeLogin(login, { name: 'Gate login', username: 'gate-2' });
      await expect(page.locator(`[data-connection-login] option[value="${login}"]`)).toHaveText('Gate login (gate-2)');
      await page.locator('[data-connection-save]').click();
      await expect(page.locator('[data-login-review]')).toBeVisible();
      await expect(page.locator('[data-login-review] [data-review-field="username"]')).toContainText('Theirs: gate-2');
      await expect(page.locator('[data-login-review]')).not.toContainText('typed-secret');
      expect(writes).toEqual([]);
      await page.locator('[data-login-review] input[value="theirs"]').check();
      await page.locator('[data-login-review-take]').click();
      await expect(page.locator('[data-login-username]')).toHaveValue('gate-2');

      // Its version moves with the same name and user name (a password set elsewhere): reviewed too.
      const before = received.length;
      await changeLogin(login, { name: 'Gate login', username: 'gate-2', password: 'set-elsewhere' });
      await expect.poll(() => received.slice(before).some((frame) => frame.includes(login))).toBe(true);
      await page.locator('[data-connection-save]').click();
      await expect(page.locator('[data-login-review-same]')).toContainText('Gate login (gate-2)');
      expect(writes).toEqual([]);
      await page.locator('[data-login-review-take]').click();
      const sent = page.waitForRequest((request: Request) => request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/credentials/${login}`);
      await page.locator('[data-connection-save]').click();
      expect((await sent).postDataJSON()).toEqual({ name: 'Gate login', username: 'gate-2', password: 'typed-secret' });
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
      await policy('the login reviews');
    } finally {
      await putCamera(B, (value) => ({ ...value, credential_id: null }));
    }
  });

  test('a camera’s Save held at its login, then another camera’s page: the first camera is never sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    const login = await makeLogin('Porch login', 'porch');
    await putCamera(A, (value) => ({ ...value, credential_id: login }));
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    try {
      await open(context, page);
      const policy = await watch(page);
      const writes = writesTo(page, /^\/v0\/cameras\//);
      let arrived = false;
      await page.route(`**/v0/credentials/${login}`, async (route) => {
        if (route.request().method() !== 'PUT') return route.fallback();
        arrived = true;
        await held;
        await route.fallback().catch(() => undefined);
      });
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await page.locator('[data-connection-edit]').click();
      await page.locator('[data-login-username]').fill('porch-3');
      await page.locator('[data-connection-sub]').fill(fixture.cameras[1].config.endpoints.sub!);
      await page.locator('[data-connection-save]').click();
      await expect.poll(() => arrived).toBe(true);
      await goInApp(page, `/settings/cameras/${B}`);
      await expect(page.locator('[data-connection-form]')).toHaveCount(0);
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${B}`);
      release();
      await page.waitForTimeout(1_500);
      expect(writes).toEqual([]);
      await policy('after leaving the page');
    } finally {
      release();
      await page.unroute(`**/v0/credentials/${login}`);
      await putCamera(A, (value) => ({ ...value, credential_id: null, endpoints: fixture.cameras[0].config.endpoints }));
    }
  });

  test('a new login saved with its answer lost, then Save again: one login, and the camera uses it', async ({ context, page }) => {
    test.setTimeout(120_000);
    try {
      await open(context, page);
      const policy = await watch(page, [/Failed to load resource/, /net::ERR_FAILED/, /Load failed/]);
      const puts: string[] = [];
      let lose = true;
      let readLost = true;
      await page.route('**/v0/credentials/*', async (route) => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        if (request.method() === 'PUT') {
          puts.push(path);
          if (lose) {
            lose = false;
            // The server makes the login; its answer never reaches the page.
            await route.fetch();
            return route.abort('failed');
          }
        } else if (request.method() === 'GET' && readLost) {
          readLost = false;
          return route.abort('failed');
        }
        return route.fallback();
      });
      await page.goto(`${fixture.origin}/settings/cameras/${C}`);
      await page.locator('[data-connection-edit]').click();
      await page.locator('[data-connection-login]').selectOption('new');
      await page.locator('[data-login-name]').fill('Yard login');
      await page.locator('[data-login-username]').fill('yard');
      await page.locator('[data-login-password]').fill('yard-secret');
      await page.locator('[data-connection-save]').click();
      await expect(page.locator('[data-connection-form] [data-row-line]')).toBeVisible({ timeout: 15_000 });
      await expect(page.locator('[data-connection-save]')).toBeEnabled();
      expect(await loginsNamed('Yard login')).toHaveLength(1);

      await page.locator('[data-connection-save]').click();
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0, { timeout: 15_000 });
      const made = await loginsNamed('Yard login');
      expect(made).toHaveLength(1);
      expect(new Set(puts)).toEqual(new Set([`/v0/credentials/${made[0].id}`]));
      expect((await fixture.api<Item_for_Camera>('GET', '/cameras/' + C)).value.value.credential_id).toBe(made[0].id);
      await policy('after Save again');
    } finally {
      await page.unroute('**/v0/credentials/*');
      await putCamera(C, (value) => ({ ...value, credential_id: null }));
    }
  });

  test('an admin demoted to a viewer signs in again with the snapshot held: the grid shows no camera outside the grants', async ({ context, page }) => {
    test.setTimeout(150_000);
    const person = randomUUID();
    await fixture.user(person, { role: 'admin', name: 'Soon a viewer', grants: [] });
    await open(context, page, undefined, await cookieFor(person));
    const policy = await watch(page, SIGNED_OUT);
    await page.goto(`${fixture.origin}/`);
    await expect.poll(() => tileIds(page)).toEqual([A, B, C]);

    const current = await fixture.api('GET', '/users/' + person);
    await fixture.user(person, { role: 'viewer', name: 'Soon a viewer', grants: [{ camera_id: A, live: true, playback: true }] }, current.etag ?? undefined);
    await revoke(page);
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let snapshots = 0;
    await page.route('**/v0/snapshot*', async (route) => {
      snapshots++;
      await held;
      await route.fallback();
    });
    try {
      // Every tile the page draws from here, B and C should never be among them.
      await page.evaluate(() => {
        const w = window as Window & { __tilesAdded?: string[] };
        w.__tilesAdded = [];
        new MutationObserver((records) => {
          for (const record of records) for (const node of record.addedNodes) {
            if (!(node instanceof Element)) continue;
            for (const tile of [node, ...node.querySelectorAll('a.tile')]) {
              if (tile.matches('a.tile')) w.__tilesAdded!.push(tile.getAttribute('data-camera') ?? '');
            }
          }
        }).observe(document, { subtree: true, childList: true });
      });
      const sheet = page.getByRole('dialog', { name: 'You’ve been signed out' });
      await sheet.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation(person));
      await redemption();
    await sheet.getByRole('button', { name: 'Sign in' }).click();
      await expect(sheet).toHaveCount(0);
      await expect.poll(() => snapshots).toBeGreaterThan(0);
      await page.waitForTimeout(1_000);
      expect(await tileIds(page), 'while the snapshot is held').not.toContain(B);
      expect(await tileIds(page), 'while the snapshot is held').not.toContain(C);
      release();
      await expect.poll(() => tileIds(page), { timeout: 15_000 }).toEqual([A]);
      const added = await page.evaluate(() => (window as Window & { __tilesAdded?: string[] }).__tilesAdded ?? []);
      expect(added.filter((id) => id === B || id === C)).toEqual([]);
      await policy('signed in again as a viewer');
    } finally {
      release();
      await page.unroute('**/v0/snapshot*');
    }
  });

  test('discovery’s poll waits while the connection is down, and goes on when it is back', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const socket = await droppableSocket(page);
    const policy = await watch(page, [/\/v0\/events/]);
    const job = randomUUID();
    const running = { id: job, version: 1, value: { state: 'running', expires_us: 9_000_000_000_000_000, candidates: [] } };
    let reads = 0;
    await page.route('**/v0/discoveries', (route) => route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(running) }));
    await page.route(`**/v0/discoveries/${job}`, (route) => {
      reads++;
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(running) });
    });
    await page.goto(`${fixture.origin}/settings/cameras`);
    await page.locator('[data-add-cameras]').click();
    await page.locator('[data-discovery]').getByRole('button', { name: 'Find ONVIF cameras' }).click();
    await expect.poll(() => reads).toBeGreaterThan(2);
    await socket.drop();
    await expect(page.locator('[data-sheet-offline]')).toBeVisible({ timeout: 20_000 });
    await page.waitForTimeout(500);
    const whileDown = reads;
    await page.waitForTimeout(2_000);
    expect(reads, 'reads while the connection is down').toBe(whileDown);
    socket.restore();
    await expect(page.locator('[data-sheet-offline]')).toHaveCount(0, { timeout: 20_000 });
    await expect.poll(() => reads).toBeGreaterThan(whileDown + 2);
    await page.locator('[data-settings-dialog]').getByRole('button', { name: 'Done' }).click();
    await policy('discovery');
  });

  test('an unconfirmed Remove’s read waits while the connection is down, and goes on when it is back', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const socket = await droppableSocket(page);
    const policy = await watch(page, [/\/v0\/events/, /503/, /Failed to load resource/, /net::ERR_FAILED/, /Load failed/]);
    // The removal never reaches the server, and every read of the camera answers 503 (no read), so the line stays.
    let removeSent = false;
    await page.route(`**/v0/cameras/${C}/remove`, (route) => {
      removeSent = true;
      return route.abort('failed');
    });
    let reads = 0;
    await page.route(`**/v0/cameras/${C}`, (route) => {
      if (route.request().method() !== 'GET' || !removeSent) return route.fallback();
      reads++;
      return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'Not now.' }) });
    });
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await settingsRow(page, C).locator('[data-remove-camera]').click();
      await page.locator('[data-remove-confirm]').click();
      await expect(page.locator(`[data-settings-camera="${C}"] [data-row-line="removal-unconfirmed"]`)).toBeVisible({ timeout: 20_000 });
      await expect.poll(() => reads, { timeout: 10_000 }).toBeGreaterThan(0);
      await socket.drop();
      await expect(page.locator('[data-offline-banner]')).toBeVisible({ timeout: 20_000 });
      await page.waitForTimeout(500);
      const whileDown = reads;
      await page.waitForTimeout(5_000);
      expect(reads, 'reads while the connection is down').toBe(whileDown);
      socket.restore();
      await expect(page.locator('[data-offline-banner]')).toHaveCount(0, { timeout: 20_000 });
      await expect.poll(() => reads, { timeout: 10_000 }).toBeGreaterThan(whileDown);
      await policy('the removal’s reads');
    } finally {
      await page.unroute(`**/v0/cameras/${C}/remove`);
      await page.unroute(`**/v0/cameras/${C}`);
    }
    expect(await serverOrder()).toContain(C);
  });

  test('on a phone the grip, the chevron and Connection’s Edit… are finger-sized, and a finger’s drag scrolls the list at its edge', async ({ browser }) => {
    test.setTimeout(120_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true });
    try {
      const page = await context.newPage();
      await open(context, page, { width: 390, height: 600 });
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      for (const selector of [`[data-camera-grip="${A}"]`, `[data-settings-camera="${A}"] a.chevron`]) {
        const box = (await page.locator(selector).boundingBox())!;
        expect(box.width, selector).toBeGreaterThanOrEqual(44);
        expect(box.height, selector).toBeGreaterThanOrEqual(44);
      }
      // Camera’s Web Page in the list row is finger-tall too.
      const webBox = (await page.locator(`[data-settings-camera="${A}"] [data-camera-web-page="list"]`).boundingBox())!;
      expect(webBox.height).toBeGreaterThanOrEqual(44);
      // ↑ and ↓ on the grip still move a camera.
      await page.locator(`[data-camera-grip="${A}"]`).focus();
      const stepped = orderPut(page);
      await page.keyboard.press('ArrowDown');
      expect((await stepped).postDataJSON()).toEqual({ camera_ids: [B, A, C] });
      await expect.poll(serverOrder).toEqual([B, A, C]);
      await setOrder([A, B, C]);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);

      // A finger holds Camera 1's grip at the bottom edge of the screen: the list scrolls. It lets go (cancelled), so
      // nothing is sent.
      await page.evaluate(() => window.scrollTo(0, 0));
      const scroller = () => page.evaluate(() => {
        let element: Element | null = document.querySelector('[data-camera-list]');
        for (element = element?.parentElement ?? null; element; element = element.parentElement) {
          const style = getComputedStyle(element);
          if (/(auto|scroll)/.test(style.overflowY) && element.scrollHeight > element.clientHeight) return element.scrollTop;
        }
        return (document.scrollingElement ?? document.documentElement).scrollTop;
      });
      const before = await scroller();
      const grip = page.locator(`[data-camera-grip="${A}"]`);
      await grip.scrollIntoViewIfNeeded();
      const start = await scroller();
      await grip.evaluate((element, bottom) => {
        const box = element.getBoundingClientRect();
        const init = { pointerId: 41, pointerType: 'touch', isPrimary: true, bubbles: true, cancelable: true, clientX: box.x + box.width / 2 };
        element.dispatchEvent(new PointerEvent('pointerdown', { ...init, button: 0, buttons: 1, clientY: box.y + box.height / 2 }));
        element.dispatchEvent(new PointerEvent('pointermove', { ...init, buttons: 1, clientY: bottom - 8 }));
      }, 600);
      await expect.poll(scroller).toBeGreaterThan(start);
      await grip.evaluate((element) => element.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 41, pointerType: 'touch', bubbles: true })));
      expect(before).toBeLessThanOrEqual(start);
      expect(await serverOrder()).toEqual([A, B, C]);

      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const edit = (await page.locator('[data-connection-edit]').boundingBox())!;
      expect(edit.width).toBeGreaterThanOrEqual(44);
      expect(edit.height).toBeGreaterThanOrEqual(44);

      // The sheets' buttons are stacked with Save on top: Tab meets Save before Cancel (main's aa718b9a).
      await page.locator('[data-camera-rename]').click();
      await page.locator('[data-rename-name]').fill('Camera 1 again');
      await page.locator('[data-rename-name]').focus();
      await page.keyboard.press('Tab');
      await expect(page.locator('[data-rename-save]')).toBeFocused();
      await page.keyboard.press('Tab');
      await expect(page.locator('[data-settings-dialog] [data-sheet-buttons] button', { hasText: 'Cancel' })).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
      await page.locator('[data-connection-edit]').click();
      await page.locator('[data-connection-login]').focus();
      await page.keyboard.press('Tab');
      await expect(page.locator('[data-connection-save]')).toBeFocused();
      await page.keyboard.press('Tab');
      await expect(page.locator('[data-settings-dialog] [data-sheet-buttons] button', { hasText: 'Cancel' })).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
      expect(await page.locator('[data-camera-title], h1').first().textContent()).not.toContain('Camera 1 again');
      await policy('phone targets');
    } finally {
      await context.close();
    }
  });

  test('Hidden A, Active B, Hidden C; A moved down past B: the camera list’s Hidden group still has A before C', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await fixture.setCameraState(A, 'hidden');
    await fixture.setCameraState(C, 'hidden');
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(settingsRow(page, A)).toHaveAttribute('data-state', 'hidden');
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      const sent = orderPut(page);
      await dragRow(page, A, B, 'below');
      expect((await sent).postDataJSON()).toEqual({ camera_ids: [B, A, C] });
      await expect.poll(serverOrder).toEqual([B, A, C]);

      await page.goto(`${fixture.origin}/camera/${B}`);
      await page.locator('[data-switcher-button]').click();
      const listed = () => page.locator('[data-switcher-row]').evaluateAll((items) => items.map((item) => item.getAttribute('data-switcher-row')));
      await expect.poll(listed).toEqual([B, A, C]);
      await expect(page.locator('[data-switcher-group="hidden"]')).toBeVisible();
      await policy('the interleaved order');
    } finally {
      await fixture.setCameraState(A, 'active');
      await fixture.setCameraState(C, 'active');
      await setOrder([A, B, C]);
    }
  });

  /** Requests the page sends to this path (any method), as they go. */
  function requestsTo(page: Page, path: string) {
    const seen: string[] = [];
    page.on('request', (request) => {
      if (new URL(request.url()).pathname === path) seen.push(request.method());
    });
    return seen;
  }
  /** A response this test answers in place of the server, held until `release()`. */
  function holdable() {
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    return { held, release };
  }
  const unavailable = { status: 503, contentType: 'application/json', headers: { 'cache-control': 'no-store' }, body: JSON.stringify({ code: 'unavailable', message: 'Not now.' }) };

  test('with the mirror held, a user-name edit while the password changed elsewhere is answered 412 and goes to review, with one PUT', async ({ context, page }) => {
    test.setTimeout(120_000);
    const login = await makeLogin('Shed login', 'shed');
    await putCamera(B, (value) => ({ ...value, credential_id: login }));
    try {
      await open(context, page);
      const mirror = await holdableMirror(page);
      const policy = await watch(page, [/412/]);
      const credentialPuts = writesTo(page, new RegExp(`^/v0/credentials/${login}$`));
      const cameraWrites = writesTo(page, /^\/v0\/cameras\//);
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(page.locator('[data-camera-login]')).toHaveText('Shed login (shed)');
      // From here the page hears of no change: the password changes on another device, and the sheet still has version 1.
      mirror.hold();
      await page.locator('[data-connection-edit]').click();
      await page.locator('[data-login-username]').fill('shed-2');
      await changeLogin(login, { name: 'Shed login', username: 'shed', password: 'set-elsewhere' });
      await page.locator('[data-connection-save]').click();
      // The 412 is not retried with the newer version: the person sees the review.
      await expect(page.locator('[data-login-review]')).toBeVisible({ timeout: 15_000 });
      expect(credentialPuts).toEqual([`PUT /v0/credentials/${login}`]);
      expect(cameraWrites).toEqual([]);
      expect((await fixture.api<{ value: { username: string } }>('GET', '/credentials/' + login)).value.value.username).toBe('shed');
      mirror.release();
      await policy('the login review after a 412');
    } finally {
      await putCamera(B, (value) => ({ ...value, credential_id: null }));
    }
  });

  test('an order PUT held, then a camera’s page, then the PUT answered 403: the list that sent it is gone, so no access check', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/403/, /Failed to load resource/, /net::ERR_FAILED/, /Load failed/]);
    const hold = holdable();
    let arrived = false;
    await page.route('**/v0/camera-order', async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      arrived = true;
      await hold.held;
      await route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ code: 'forbidden', message: 'Not allowed.' }) }).catch(() => undefined);
    });
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await dragRow(page, C, A, 'above');
      await expect.poll(() => arrived).toBe(true);
      await goInApp(page, `/settings/cameras/${A}`);
      await expect(page).toHaveURL(new RegExp(`/settings/cameras/${A}$`));
      const sessionReads = requestsTo(page, '/v0/session');
      hold.release();
      await expect(page.getByRole('heading', { level: 1, name: 'Camera 1' })).toBeVisible();
      await expect(page.locator('[data-settings-unsaved]')).toContainText("Camera order wasn't saved.");
      await page.waitForTimeout(2_000);
      expect(sessionReads, 'access checks after the late 403').toEqual([]);
      expect(await serverOrder()).toEqual([A, B, C]);
      await policy('after the late 403');
    } finally {
      hold.release();
      await page.unroute('**/v0/camera-order');
    }
  });

  test('a Rename cancelled while its save is held, then Rename opened again: the old save’s answer leaves the new sheet open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/Failed to load resource/, /net::ERR_FAILED/, /Load failed/]);
    const hold = holdable();
    let arrived = false;
    await page.route(`**/v0/cameras/${B}`, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      arrived = true;
      await hold.held;
      await route.fallback().catch(() => undefined);
    });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await page.locator('[data-camera-rename]').click();
      await page.locator('[data-rename-name]').fill('Cancelled name');
      await page.locator('[data-rename-save]').click();
      await expect.poll(() => arrived).toBe(true);
      await page.locator('[data-settings-dialog] [data-sheet-buttons] button', { hasText: 'Cancel' }).click();
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
      await page.locator('[data-camera-rename]').click();
      await expect(page.locator('[data-rename-name]')).toBeVisible();
      hold.release();
      await page.waitForTimeout(2_000);
      // The sheet opened after the cancelled one is still open.
      await expect(page.locator('[data-rename-name]')).toBeVisible();
      await policy('after the cancelled rename’s answer');
    } finally {
      hold.release();
      await page.unroute(`**/v0/cameras/${B}`);
      await fixture.rename(1, 'Camera 2');
    }
  });

  /** Holds Camera 3's grip and moves it above Camera 1, without letting go: the preview shows C, A, B. */
  async function dragCAboveA(page: Page) {
    const grip = page.locator(`[data-camera-grip="${C}"]`);
    const from = (await grip.boundingBox())!;
    const top = (await settingsRow(page, A).boundingBox())!;
    await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
    await page.mouse.down();
    await page.mouse.move(from.x + from.width / 2, top.y + 4, { steps: 10 });
    await expect.poll(() => rows(page)).toEqual([C, A, B]);
  }
  /** After a cancelled drag: nothing was sent, and a new drag sends its order. */
  async function nothingSentThenANewDragWorks(page: Page, writes: string[]) {
    await page.waitForTimeout(1_000);
    expect(writes, 'sent by the cancelled drag').toEqual([]);
    expect(await serverOrder()).toEqual([A, B, C]);
    const sent = orderPut(page);
    await dragRow(page, B, A, 'above');
    expect((await sent).postDataJSON()).toEqual({ camera_ids: [B, A, C] });
    await expect.poll(serverOrder).toEqual([B, A, C]);
  }

  test('Esc mid-drag cancels it: the preview goes, the release sends nothing, Settings stays, and a new drag works', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const writes = writesTo(page, /^\/v0\/camera-order$/);
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await dragCAboveA(page);
      await page.keyboard.press('Escape');
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await page.mouse.up();
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
      await nothingSentThenANewDragWorks(page, writes);
      await policy('after Esc');
    } finally {
      await setOrder([A, B, C]);
    }
  });

  test('Esc with a modifier, held down or composing mid-drag leaves the drag; Esc alone cancels it', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const writes = writesTo(page, /^\/v0\/camera-order$/);
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await dragCAboveA(page);
      for (const key of ['Shift+Escape', 'Alt+Escape', 'ControlOrMeta+Escape']) {
        await page.keyboard.press(key);
        expect(await rows(page), key).toEqual([C, A, B]);
      }
      for (const init of [{ repeat: true }, { isComposing: true }]) {
        await page.evaluate((init) => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true, ...init })), init);
        expect(await rows(page), JSON.stringify(init)).toEqual([C, A, B]);
      }
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
      await page.keyboard.press('Escape');
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await page.mouse.up();
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
      await nothingSentThenANewDragWorks(page, writes);
      await policy('Esc variants mid-drag');
    } finally {
      await setOrder([A, B, C]);
    }
  });

  test('the window losing focus mid-drag cancels it: the preview goes, the release sends nothing, and a new drag works', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const writes = writesTo(page, /^\/v0\/camera-order$/);
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await dragCAboveA(page);
      await page.evaluate(() => window.dispatchEvent(new Event('blur')));
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await page.mouse.up();
      await nothingSentThenANewDragWorks(page, writes);
      await policy('after the blur');
    } finally {
      await setOrder([A, B, C]);
    }
  });

  test('a pointer back over the page with its button already released cancels the drag, and a new drag works', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const writes = writesTo(page, /^\/v0\/camera-order$/);
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      const top = (await settingsRow(page, A).boundingBox())!;
      // A mouse drags C's grip above A, then its button is let go outside the window (no pointerup reaches the page);
      // it comes back over the page with no button down.
      await page.locator(`[data-camera-grip="${C}"]`).evaluate((element, y) => {
        const box = element.getBoundingClientRect();
        const init = { pointerId: 42, pointerType: 'mouse', isPrimary: true, bubbles: true, cancelable: true, clientX: box.x + box.width / 2 };
        element.dispatchEvent(new PointerEvent('pointerdown', { ...init, button: 0, buttons: 1, clientY: box.y + box.height / 2 }));
        element.dispatchEvent(new PointerEvent('pointermove', { ...init, button: -1, buttons: 1, clientY: y }));
      }, top.y + 4);
      await expect.poll(() => rows(page)).toEqual([C, A, B]);
      await page.evaluate((y) => {
        document.body.dispatchEvent(new PointerEvent('pointermove', { pointerId: 42, pointerType: 'mouse', isPrimary: true, bubbles: true, button: -1, buttons: 0, clientX: 20, clientY: y }));
      }, top.y + 4);
      await expect.poll(() => rows(page)).toEqual([A, B, C]);
      await nothingSentThenANewDragWorks(page, writes);
      await policy('after the pointer came back');
    } finally {
      await setOrder([A, B, C]);
    }
  });

  test('a discovery read held as the connection drops and answered 503: no error, and once it is back the job is read again to the end', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const socket = await droppableSocket(page);
    const policy = await watch(page, [/\/v0\/events/, /503/]);
    const job = randomUUID();
    const state = (value: 'running' | 'complete') => ({ id: job, version: 1, value: { state: value, expires_us: 9_000_000_000_000_000, candidates: [] } });
    let reads = 0;
    let holdNext = false;
    let heldArrived = false;
    const hold = holdable();
    /** What the reads after the outage answer, in turn. */
    const after: ('running' | 'complete')[] = [];
    let readsAfter = 0;
    await page.route('**/v0/discoveries', (route) => route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(state('running')) }));
    await page.route(`**/v0/discoveries/${job}`, async (route) => {
      reads++;
      if (holdNext) {
        holdNext = false;
        heldArrived = true;
        await hold.held;
        return route.fulfill(unavailable).catch(() => undefined);
      }
      if (after.length) {
        readsAfter++;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(state(after.shift()!)) });
      }
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(state('running')) });
    });
    try {
      await page.goto(`${fixture.origin}/settings/cameras`);
      await page.locator('[data-add-cameras]').click();
      await page.locator('[data-discovery]').getByRole('button', { name: 'Find ONVIF cameras' }).click();
      await expect.poll(() => reads).toBeGreaterThan(1);
      holdNext = true;
      await expect.poll(() => heldArrived).toBe(true);
      await socket.drop();
      await expect(page.locator('[data-sheet-offline]')).toBeVisible({ timeout: 20_000 });
      // The read that was in flight answers 503 during the outage: it is no answer, and no error is shown.
      hold.release();
      await page.waitForTimeout(1_500);
      await expect(page.locator('[data-discovery] [role="alert"]')).toHaveCount(0);
      const whileDown = reads;
      await page.waitForTimeout(1_500);
      expect(reads, 'reads while the connection is down').toBe(whileDown);
      // Back: the job is read again (running), then again (complete), and the sheet shows its end.
      after.push('running', 'complete');
      socket.restore();
      await expect(page.locator('[data-sheet-offline]')).toHaveCount(0, { timeout: 20_000 });
      await expect(page.locator('[data-discovery]')).toContainText('No cameras found.', { timeout: 15_000 });
      expect(readsAfter).toBe(2);
      await page.waitForTimeout(1_000);
      expect(reads, 'no read after the job ended').toBe(whileDown + 2);
      await expect(page.locator('[data-discovery] [role="alert"]')).toHaveCount(0);
      await page.locator('[data-settings-dialog]').getByRole('button', { name: 'Done' }).click();
      await policy('discovery after the outage');
    } finally {
      hold.release();
    }
  });

  test('a new login saved, the camera’s PUT committed and its answer lost: the camera is read back and the sheet says Saved', async ({ context, page }) => {
    test.setTimeout(120_000);
    try {
      await open(context, page);
      const policy = await watch(page, [/Failed to load resource/, /net::ERR_FAILED/, /Load failed/]);
      let lost = false;
      await page.route(`**/v0/cameras/${C}`, async (route) => {
        if (route.request().method() !== 'PUT' || lost) return route.fallback();
        lost = true;
        // The server saves the camera; its answer never reaches the page.
        await route.fetch();
        return route.abort('failed');
      });
      // The camera's health changes once the server reconnects with the new login, and that clears "Saved.": the
      // page hears no event until the line has been seen (the line was gone first in WebKit).
      const mirror = await holdableMirror(page);
      await page.goto(`${fixture.origin}/settings/cameras/${C}`);
      await page.locator('[data-connection-edit]').click();
      await page.locator('[data-connection-login]').selectOption('new');
      await page.locator('[data-login-name]').fill('Barn login');
      await page.locator('[data-login-username]').fill('barn');
      await page.locator('[data-login-password]').fill('barn-secret');
      mirror.hold();
      await page.locator('[data-connection-save]').click();
      await expect(page.locator('[data-settings-dialog]')).toHaveCount(0, { timeout: 15_000 });
      await expect(page.locator('[data-connection-saved]')).toHaveText(/^Saved\./);
      mirror.release();
      expect(lost).toBe(true);
      const made = await loginsNamed('Barn login');
      expect(made).toHaveLength(1);
      expect((await fixture.api<Item_for_Camera>('GET', '/cameras/' + C)).value.value.credential_id).toBe(made[0].id);
      await policy('after the lost camera answer');
    } finally {
      await page.unroute(`**/v0/cameras/${C}`);
      await putCamera(C, (value) => ({ ...value, credential_id: null }));
    }
  });

  test('screenshots, with a sample scene for every camera picture', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_CAMERA_SETTINGS_SHOTS || browserName !== 'chromium', 'Only with SW_CAMERA_SETTINGS_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    const scenes = { [A]: 'carport-person', [B]: 'yard', [C]: 'porch' } as const;
    const served = await routeSampleStills(context, scenes, 'porch');
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const zone = randomUUID();
    const mask = randomUUID();
    // On the carport: the drive in front of it, and the neighbour's house over the fence masked.
    await fixture.api('PUT', '/zones/' + zone, {
      camera_id: A, name: 'Driveway', classes: [1, 2],
      polygon: [{ x: 0.03, y: 0.64 }, { x: 0.78, y: 0.6 }, { x: 0.8, y: 0.96 }, { x: 0.03, y: 0.96 }],
    }, { 'If-None-Match': '*' });
    await fixture.api('PUT', '/masks/' + mask, {
      camera_id: A, name: 'Neighbour', applies_to: 'motion',
      polygon: [{ x: 0.59, y: 0.06 }, { x: 0.78, y: 0.06 }, { x: 0.78, y: 0.27 }, { x: 0.59, y: 0.27 }],
    }, { 'If-None-Match': '*' });
    const shots = join(root, 'web/test-results/shots/ui-sw2');
    await mkdir(shots, { recursive: true });
    try {
      for (const [name, size] of [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]] as const) {
        await page.setViewportSize(size);
        await page.goto(`${fixture.origin}/settings/cameras`);
        await expect(settingsRow(page, A).locator('[data-state-words]')).toHaveText('Live', { timeout: 20_000 });
        await page.waitForTimeout(500);
        await expectSampleStills(page, served, scenes);
        await writeFile(join(shots, `cameras-${name}.png`), await page.screenshot());
        await page.goto(`${fixture.origin}/settings/cameras/${A}`);
        await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live', { timeout: 20_000 });
        await page.waitForTimeout(500);
        await expectSampleStills(page, served, { [A]: scenes[A] });
        await writeFile(join(shots, `camera-${name}.png`), await page.screenshot());
        // The page scrolls inside the Settings screen: its lower half (Connection) in a second picture.
        await page.locator('[data-settings-group="connection"]').scrollIntoViewIfNeeded();
        await page.evaluate(() => {
          for (const element of document.querySelectorAll('[data-settings-screen] *')) {
            if (element.scrollHeight > element.clientHeight + 1 && getComputedStyle(element).overflowY !== 'visible') element.scrollTop = element.scrollHeight;
          }
        });
        await page.waitForTimeout(200);
        await expectSampleStills(page, served, { [A]: scenes[A] });
        await writeFile(join(shots, `camera-${name}-lower.png`), await page.screenshot());
      }
    } finally {
      for (const path of ['/zones/' + zone, '/masks/' + mask]) {
        const current = await fixture.api('GET', path);
        await fixture.api('DELETE', path, undefined, { 'If-Match': current.etag ?? '' });
      }
    }
  });

  test('screenshots: camera list rows, camera page header and Connection', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_CAMERA_PAGES_SHOTS || browserName !== 'chromium', 'Only with SW_CAMERA_PAGES_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await putCamera(A, (value) => ({ ...value, management: { driver: 'onvif', url: 'https://192.0.2.31:8443/onvif/device_service' } }));
    await useLoopbackApp(context, fixture.origin);
    const scenes = { [A]: 'carport-person', [B]: 'yard', [C]: 'porch' } as const;
    const served = await routeSampleStills(context, scenes, 'porch');
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const shots = join(root, 'web/test-results/shots/p30');
    await mkdir(shots, { recursive: true });
    try {
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(settingsRow(page, A).locator('[data-state-words]')).toHaveText('Live', { timeout: 20_000 });
      await expect(settingsRow(page, B).locator('[data-state-words]')).toHaveText('Live', { timeout: 20_000 });
      await expect(settingsRow(page, A).locator('[data-camera-web-page="list"]')).toBeVisible();
      await page.waitForTimeout(500);
      await expectSampleStills(page, served, scenes);
      await writeFile(join(shots, 'camera-list.png'), await page.screenshot());

      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live', { timeout: 20_000 });
      await expect(page.locator('[data-camera-web-page="header"]')).toBeVisible();
      await page.waitForTimeout(500);
      await expectSampleStills(page, served, { [A]: scenes[A] });
      await writeFile(join(shots, 'camera-header.png'), await page.screenshot());

      await page.locator('[data-settings-group="connection"]').scrollIntoViewIfNeeded();
      await expect(page.locator('[data-settings-row="management"] [data-camera-web-page="connection"]')).toBeVisible();
      await page.waitForTimeout(200);
      await expectSampleStills(page, served, { [A]: scenes[A] });
      await writeFile(join(shots, 'camera-connection.png'), await page.screenshot());
    } finally {
      await putCamera(A, (value) => ({ ...value, management: null }));
    }
  });

  test('step to the previous or next camera from a camera’s settings page', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const prevBtn = page.locator('[data-camera-step="prev"]');
    const nextBtn = page.locator('[data-camera-step="next"]');
    const heading = page.getByRole('heading', { level: 1 });

    // Open Camera 2 (middle camera) from the list, then check stepping, accessible names, tooltips and wrapping.
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);
    await settingsRow(page, B).locator('[data-camera-link]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${B}`);
    await expect(heading).toHaveText('Camera 2');
    await expect(page.getByRole('button', { name: 'Previous camera: Camera 1' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Next camera: Camera 3' })).toBeVisible();
    await expect(prevBtn).toHaveAttribute('title', 'Previous camera: Camera 1');
    await expect(nextBtn).toHaveAttribute('title', 'Next camera: Camera 3');

    // Not shown on the Streams or Detection sub-pages.
    await page.goto(`${fixture.origin}/settings/cameras/${B}/streams`);
    await expect(page.locator('[data-settings-group="main-stream"], [data-settings-group="sub-stream"]').first()).toBeVisible();
    await expect(page.locator('[data-camera-stepper]')).toHaveCount(0);
    await page.goto(`${fixture.origin}/settings/cameras/${B}/detection`);
    await expect(page.locator('[data-settings-group="advanced-detection"]')).toBeVisible();
    await expect(page.locator('[data-camera-stepper]')).toHaveCount(0);

    // Return via the list so history is [list, B].
    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);
    await settingsRow(page, B).locator('[data-camera-link]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${B}`);

    // Step forward from B -> C (last), wrap C -> A (first), wrap back A -> C (last).
    await nextBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
    await expect(heading).toHaveText('Camera 3');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');

    await nextBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}`);
    await expect(heading).toHaveText('Camera 1');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 3');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 2');

    await prevBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
    await expect(heading).toHaveText('Camera 3');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');

    // After three steps, browser Back returns straight to the camera list.
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);

    // Open B again, step three times, and "‹ Cameras" also returns to the list.
    await settingsRow(page, B).locator('[data-camera-link]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${B}`);
    await expect(heading).toHaveText('Camera 2');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 1');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 3');
    await prevBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}`);
    await expect(heading).toHaveText('Camera 1');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 3');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 2');
    await prevBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
    await expect(heading).toHaveText('Camera 3');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');
    await prevBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${B}`);
    await expect(heading).toHaveText('Camera 2');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 1');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 3');
    await page.locator('[data-settings-back]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras`);
    await expect.poll(() => rows(page)).toEqual([A, B, C]);

    // Follow the server's order and include Hidden and Disabled cameras.
    await setOrder([C, A, B]);
    await fixture.setCameraState(C, 'hidden');
    await fixture.setCameraState(A, 'disabled');
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await expect(heading).toHaveText('Camera 1');
      await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 3');
      await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 2');
      await prevBtn.click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
      await expect(heading).toHaveText('Camera 3');
      await expect(page.locator(`[data-camera-page="${C}"]`)).toHaveAttribute('data-state', 'hidden');
      await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
      await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');
      await nextBtn.click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}`);
      await expect(heading).toHaveText('Camera 1');
      await expect(page.locator(`[data-camera-page="${A}"]`)).toHaveAttribute('data-state', 'disabled');
      await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 3');
      await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 2');
    } finally {
      await fixture.setCameraState(C, 'active');
      await fixture.setCameraState(A, 'active');
      await setOrder([A, B, C]);
    }

    // Keyboard activation on the buttons themselves (Enter and Space).
    await page.goto(`${fixture.origin}/settings/cameras/${C}`);
    await expect(heading).toHaveText('Camera 3');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');
    await prevBtn.focus();
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${B}`);
    await expect(heading).toHaveText('Camera 2');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 1');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 3');
    await nextBtn.focus();
    await page.keyboard.press('Space');
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
    await expect(heading).toHaveText('Camera 3');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');

    // Phone viewport: both buttons are at least 44×44 and don't overlap the title.
    await page.setViewportSize({ width: 390, height: 844 });
    await page.evaluate(() => {
      const content = document.querySelector('[data-settings-screen] .content');
      if (content) content.scrollTop = 0;
    });
    await expect(prevBtn).toBeVisible();
    await expect(nextBtn).toBeVisible();
    const titleBox = (await heading.boundingBox())!;
    const prevBox = (await prevBtn.boundingBox())!;
    const nextBox = (await nextBtn.boundingBox())!;
    expect(prevBox.width).toBeGreaterThanOrEqual(44);
    expect(prevBox.height).toBeGreaterThanOrEqual(44);
    expect(nextBox.width).toBeGreaterThanOrEqual(44);
    expect(nextBox.height).toBeGreaterThanOrEqual(44);
    for (const box of [prevBox, nextBox]) {
      const clear = box.x >= titleBox.x + titleBox.width || box.x + box.width <= titleBox.x
        || box.y >= titleBox.y + titleBox.height || box.y + box.height <= titleBox.y;
      expect(clear).toBe(true);
    }

    await policy('camera stepper');
  });

  test('screenshots: camera page header with stepper at 1440×900, 390×844, and 390×844 long name', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_CAMERA_STEPPER_SHOTS || browserName !== 'chromium', 'Only with SW_CAMERA_STEPPER_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    const scenes = { [A]: 'carport-person', [B]: 'yard', [C]: 'porch' } as const;
    const served = await routeSampleStills(context, scenes, 'porch');
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const shots = join(root, 'web/test-results/shots/p31');
    await mkdir(shots, { recursive: true });

    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(`${fixture.origin}/settings/cameras/${B}`);
    await expect(page.locator('[data-camera-status] [data-state-words]')).toHaveText('Live', { timeout: 20_000 });
    await expect(page.locator('[data-camera-stepper]')).toBeVisible();
    await page.waitForTimeout(500);
    await expectSampleStills(page, served, { [B]: scenes[B] });
    await writeFile(join(shots, 'camera-header-1440.png'), await page.screenshot());

    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.locator('[data-camera-stepper]')).toBeVisible();
    await page.waitForTimeout(300);
    await expectSampleStills(page, served, { [B]: scenes[B] });
    await writeFile(join(shots, 'camera-header-390.png'), await page.screenshot());

    const longCamera = 'North Driveway Gate and Front Porch Entryway Camera';
    await putCamera(B, (value) => ({ ...value, name: longCamera }));
    try {
      await expect(page.getByRole('heading', { level: 1 })).toHaveText(longCamera);
      await expect(page.locator('[data-camera-stepper]')).toBeVisible();
      await page.waitForTimeout(300);
      await expectSampleStills(page, served, { [B]: scenes[B] });
      await writeFile(join(shots, 'camera-header-long-390.png'), await page.screenshot());
    } finally {
      await putCamera(B, (value) => ({ ...value, name: 'Camera 2' }));
    }
  });
});

test.describe('camera stepper', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let A: string, B: string, C: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(3, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    [A, B, C] = fixture.cameras.map((camera) => camera.id);
    await fixture.picturesReadable();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  async function putCamera(id: string, change: (value: PutCamera) => PutCamera) {
    const current = await fixture.api<Item_for_Camera>('GET', '/cameras/' + id);
    const { enabled: _enabled, ...value } = current.value.value as PutCamera & { enabled?: boolean };
    await fixture.api('PUT', '/cameras/' + id, change(value as PutCamera), { 'If-Match': current.etag ?? '' });
  }

  async function droppableSocket(page: Page) {
    let blocked = false;
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (blocked) {
        ws.close();
        return;
      }
      sockets.push(ws);
      ws.connectToServer();
    });
    return {
      async drop() {
        blocked = true;
        for (const ws of sockets.splice(0)) await ws.close();
      },
      restore() { blocked = false; },
    };
  }

  test('scroll keeping clamps to shorter groups, settles after a delayed portrait picture, and yields to user scroll', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const content = page.locator('[data-settings-screen] .content');
    const heading = page.getByRole('heading', { level: 1 });
    const prevBtn = page.locator('[data-camera-step="prev"]');
    const nextBtn = page.locator('[data-camera-step="next"]');
    const landscape = greyStill(320, 180);
    const portrait = greyStill(180, 360);
    const zoneIds: string[] = [];
    const square = (index: number): Point[] => {
      const x = (index % 4) * 0.2;
      const y = Math.floor(index / 4) * 0.25;
      return [{ x, y }, { x: x + 0.12, y }, { x: x + 0.12, y: y + 0.12 }, { x, y: y + 0.12 }];
    };
    let holdC: Promise<void> | null = null;
    let releaseC: (() => void) | null = null;
    const armHoldC = () => {
      holdC = new Promise<void>((resolve) => { releaseC = resolve; });
    };
    const releaseHoldC = () => {
      releaseC?.();
      releaseC = null;
      holdC = null;
    };
    await context.route(CAMERA_PICTURE, async (route) => {
      const url = route.request().url();
      if (url.includes(`/v0/cameras/${C}/`)) {
        const waiting = holdC;
        if (waiting) await waiting;
        return route.fulfill(standInPicture(portrait));
      }
      return route.fulfill(standInPicture(landscape));
    });
    try {
      // Create 12 zones on Camera B so B's Zones and masks group is deterministically much taller than C's (0 zones).
      for (let i = 0; i < 12; i++) {
        const id = randomUUID();
        await fixture.api('PUT', `/zones/${id}`, { camera_id: B, name: `Zone ${String(i + 1).padStart(2, '0')}`, polygon: square(i), classes: [] } satisfies PutZone, { 'If-None-Match': '*' });
        zoneIds.push(id);
      }

      for (const [label, fullViewport, anchorViewport] of [
        ['desktop', { width: 1440, height: 900 }, { width: 1440, height: 480 }],
        ['phone', { width: 390, height: 844 }, { width: 390, height: 480 }],
      ] as const) {
        // 1. Delayed portrait picture in Zones above anchor Connection on C: Connection must stay settled after the picture arrives.
        // Use a shorter viewport height so Connection scrolls all the way to the top edge (Zones completely above it).
        await page.setViewportSize(anchorViewport);
        armHoldC();
        await page.goto(`${fixture.origin}/settings/cameras/${B}`);
        await expect(heading).toHaveText('Camera 2');
        await expect(page.locator('[data-zone]')).toHaveCount(12);
        await expect(page.locator('[data-settings-group="zones"] [data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
        const bConnection = page.locator('[data-settings-group="connection"]');
        await bConnection.evaluate((element) => element.scrollIntoView({ block: 'start' }));
        const anchorContentTop = await content.evaluate((element) => element.getBoundingClientRect().top);
        const bZonesBottom = await page.locator('[data-settings-group="zones"]').evaluate((element) => element.getBoundingClientRect().bottom);
        expect(bZonesBottom, `${label}: Zones scrolled above top edge so Connection is the anchor`).toBeLessThanOrEqual(anchorContentTop + 1);
        const beforeScroll = await content.evaluate((element) => element.scrollTop);
        expect(beforeScroll, label).toBeGreaterThan(200);
        const beforeTop = await bConnection.evaluate((element) => element.getBoundingClientRect().top);

        await nextBtn.evaluate((button: HTMLButtonElement) => button.click());
        await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
        await expect(heading).toHaveText('Camera 3');
        await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
        await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');
        const cZones = page.locator('[data-settings-group="zones"]');
        await expect(cZones.locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'empty');
        await page.waitForTimeout(100);
        const initialZonesHeight = await cZones.evaluate((element) => element.getBoundingClientRect().height);

        releaseHoldC();
        await expect(cZones.locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
        await page.waitForTimeout(200);
        const settledZonesHeight = await cZones.evaluate((element) => element.getBoundingClientRect().height);
        expect(settledZonesHeight, `${label}: delayed portrait grew Zones above Connection`).toBeGreaterThan(initialZonesHeight + 80);
        const settledTop = await page.locator('[data-settings-group="connection"]').evaluate((element) => element.getBoundingClientRect().top);
        expect(Math.abs(settledTop - beforeTop), `${label}: Connection settled within 4px`).toBeLessThanOrEqual(4);

        // 2. A user's wheel scroll during the restoration window cancels the late correction.
        armHoldC();
        await page.goto(`${fixture.origin}/settings/cameras/${B}`);
        await expect(heading).toHaveText('Camera 2');
        await expect(page.locator('[data-zone]')).toHaveCount(12);
        await expect(page.locator('[data-settings-group="zones"] [data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
        await page.locator('[data-settings-group="connection"]').evaluate((element) => element.scrollIntoView({ block: 'start' }));
        await nextBtn.evaluate((button: HTMLButtonElement) => button.click());
        await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
        await expect(heading).toHaveText('Camera 3');
        await page.waitForTimeout(80);
        const restoredTop = await content.evaluate((element) => element.scrollTop);
        const box = (await content.boundingBox())!;
        await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
        await page.mouse.wheel(0, -260);
        await expect.poll(() => content.evaluate((element) => element.scrollTop)).toBeLessThan(restoredTop - 40);
        const userScrollTop = await content.evaluate((element) => element.scrollTop);

        releaseHoldC();
        await expect(page.locator('[data-settings-group="zones"] [data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
        await page.waitForTimeout(200);
        const afterLatePictureTop = await content.evaluate((element) => element.scrollTop);
        expect(Math.abs(afterLatePictureTop - userScrollTop), `${label}: late picture must not override user scroll`).toBeLessThanOrEqual(4);

        // 3. Deep inside B's taller Zones group at full viewport -> stepping to C keeps C's shorter Zones group in view (never above the viewport).
        await page.setViewportSize(fullViewport);
        await page.goto(`${fixture.origin}/settings/cameras/${B}`);
        await expect(heading).toHaveText('Camera 2');
        await expect(page.locator('[data-zone]')).toHaveCount(12);
        await expect(page.locator('[data-settings-group="zones"] [data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
        const bZones = page.locator('[data-settings-group="zones"]');
        const contentRect = await content.evaluate((element) => {
          const rect = element.getBoundingClientRect();
          return { top: rect.top, bottom: rect.bottom };
        });
        const deepInto = Math.min(settledZonesHeight + 60, (await bZones.evaluate((element) => element.getBoundingClientRect().height)) - 100);
        expect(deepInto, `${label}: B Zones taller than C Zones`).toBeGreaterThan(settledZonesHeight);
        await content.evaluate((element, depth) => {
          const zones = element.querySelector('[data-settings-group="zones"]')!;
          element.scrollTop += zones.getBoundingClientRect().top - element.getBoundingClientRect().top + depth;
        }, deepInto);
        await nextBtn.evaluate((button: HTMLButtonElement) => button.click());
        await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
        await expect(heading).toHaveText('Camera 3');
        await expect(page.locator('[data-settings-group="zones"] [data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
        await page.waitForTimeout(200);
        const cZonesRect = await page.locator('[data-settings-group="zones"]').evaluate((element) => {
          const rect = element.getBoundingClientRect();
          return { top: rect.top, bottom: rect.bottom };
        });
        expect(cZonesRect.bottom, `${label}: shorter Zones bottom stays in view`).toBeGreaterThan(contentRect.top + 20);
        expect(cZonesRect.top, `${label}: shorter Zones top stays above viewport bottom`).toBeLessThan(contentRect.bottom);
      }
      await policy('camera stepper scroll keeping');
    } finally {
      releaseHoldC();
      await context.unroute(CAMERA_PICTURE);
      for (const id of zoneIds) {
        const current = await fixture.api<{ version: number }>('GET', `/zones/${id}`).catch(() => null);
        if (current) await fixture.api('DELETE', `/zones/${id}`, undefined, { 'If-Match': current.etag ?? '' });
      }
    }
  });

  test('long camera name wraps beside the stepper at 390 px, and a long preset header keeps left-aligned wrapped actions', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    const longCamera = 'North Driveway Gate and Front Porch Entryway Camera';
    const longPreset = 'Overnight High Sensitivity Outdoor Recording Preset';
    const presetId = randomUUID();
    await putCamera(B, (value) => ({ ...value, name: longCamera }));
    await fixture.api('PUT', `/templates/${presetId}`, { name: longPreset, settings: { main: [], sub: [] } }, { 'If-None-Match': '*' });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      const heading = page.getByRole('heading', { level: 1 });
      const stepper = page.locator('[data-camera-stepper]');
      const prevBtn = page.locator('[data-camera-step="prev"]');
      const nextBtn = page.locator('[data-camera-step="next"]');
      await expect(heading).toHaveText(longCamera);
      await expect(stepper).toBeVisible();
      const titleBox = (await heading.boundingBox())!;
      const stepperBox = (await stepper.boundingBox())!;
      const prevBox = (await prevBtn.boundingBox())!;
      const nextBox = (await nextBtn.boundingBox())!;
      const headerBox = (await page.locator('[data-settings-page="cameras"] header').boundingBox())!;
      expect(titleBox.height, 'long camera name wraps').toBeGreaterThan(40);
      expect(prevBox.width).toBeGreaterThanOrEqual(44);
      expect(prevBox.height).toBeGreaterThanOrEqual(44);
      expect(nextBox.width).toBeGreaterThanOrEqual(44);
      expect(nextBox.height).toBeGreaterThanOrEqual(44);
      // Stepper stays on the title's first line, right-aligned inside the header, with no overlap.
      expect(Math.abs(stepperBox.y - titleBox.y), 'stepper stays on title first line').toBeLessThanOrEqual(12);
      expect(Math.abs((stepperBox.x + stepperBox.width) - (headerBox.x + headerBox.width)), 'stepper stays flush right').toBeLessThanOrEqual(2);
      expect(stepperBox.x, 'stepper sits clear to the right of title').toBeGreaterThanOrEqual(titleBox.x + titleBox.width);

      // A preset page with a long name keeps main's wrapped header layout (actions wrapped below and left-aligned).
      await page.goto(`${fixture.origin}/settings/recording/presets/${presetId}`);
      const presetHeading = page.getByRole('heading', { level: 1 });
      const renameBtn = page.locator('[data-preset-rename]');
      await expect(presetHeading).toHaveText(longPreset);
      await expect(renameBtn).toBeVisible();
      const presetTitleBox = (await presetHeading.boundingBox())!;
      const renameBox = (await renameBtn.boundingBox())!;
      expect(renameBox.y, 'preset actions wrap below long title').toBeGreaterThanOrEqual(presetTitleBox.y + presetTitleBox.height - 2);
      expect(Math.abs(renameBox.x - presetTitleBox.x), 'preset actions stay left-aligned as on main').toBeLessThanOrEqual(2);
      await policy('long titles');
    } finally {
      await putCamera(B, (value) => ({ ...value, name: 'Camera 2' }));
      const current = await fixture.api<Item_for_Template>('GET', `/templates/${presetId}`).catch(() => null);
      if (current) await fixture.api('DELETE', `/templates/${presetId}`, undefined, { 'If-Match': current.etag ?? '' });
    }
  });

  test('stepper stays usable while the server isn’t answering', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const socket = await droppableSocket(page);
    const policy = await watch(page, [/\/v0\/events/, /Failed to load resource/, /net::ERR_FAILED/, /Load failed/]);
    await page.goto(`${fixture.origin}/settings/cameras/${B}`);
    const heading = page.getByRole('heading', { level: 1 });
    const prevBtn = page.locator('[data-camera-step="prev"]');
    const nextBtn = page.locator('[data-camera-step="next"]');
    await expect(heading).toHaveText('Camera 2');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 1');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 3');

    await socket.drop();
    await expect(page.locator('[data-offline-banner]')).toBeVisible({ timeout: 20_000 });
    await expect(nextBtn).toBeEnabled();
    expect(await nextBtn.evaluate((button) => button.closest('[inert]') !== null)).toBe(false);
    await nextBtn.click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${C}`);
    await expect(heading).toHaveText('Camera 3');
    await expect(prevBtn).toHaveAttribute('aria-label', 'Previous camera: Camera 2');
    await expect(nextBtn).toHaveAttribute('aria-label', 'Next camera: Camera 1');
    await expect(page.locator('[data-offline-banner]')).toBeVisible();
    socket.restore();
    await expect(page.locator('[data-offline-banner]')).toHaveCount(0, { timeout: 20_000 });
    await policy('offline camera stepper');
  });
});

test.describe('camera thumbnails from the camera’s own video', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let A: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    A = fixture.cameras[0].id;
    // Detection is off for the camera: the server stores no stills of it.
    const current = await fixture.api<Item_for_CameraAnalysis>('GET', `/cameras/${A}/analysis`);
    await fixture.api('PUT', `/cameras/${A}/analysis`, { enabled: false }, { 'If-Match': current.etag ?? '' });
    const effective = await fixture.api<EffectiveAnalysis>('GET', `/cameras/${A}/analysis/effective`);
    expect(effective.value.values.enabled).toBe(false);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  /** Every camera picture request the page sends, and the frame answers it gets. */
  function pictureTraffic(page: Page) {
    const asked: string[] = [];
    const frames: { status: number; type: string | null; cache: string | null; atUs: number }[] = [];
    page.on('request', (request) => {
      const path = new URL(request.url()).pathname;
      if (/^\/v0\/cameras\/[^/]+\/(picture|pictures|frame)$/.test(path)) asked.push(path.split('/').at(-1)!);
    });
    page.on('response', (response) => {
      if (!/\/v0\/cameras\/[^/]+\/frame$/.test(new URL(response.url()).pathname)) return;
      const headers = response.headers();
      frames.push({ status: response.status(), type: headers['content-type'] ?? null, cache: headers['cache-control'] ?? null,
        atUs: Number(headers['x-frame-us'] ?? NaN) });
    });
    return { asked, frames };
  }

  test('with only one camera, the previous/next buttons are not shown', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/cameras/${A}`);
    await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
    await expect(page.locator(`[data-camera-page="${A}"]`)).toBeVisible();
    await expect(page.locator('[data-camera-stepper]')).toHaveCount(0);
    await expect(page.locator('[data-camera-step]')).toHaveCount(0);
    await policy('one camera has no stepper');
  });

  test('the list shows a recent frame of a camera whose detection is off', async ({ context, page }) => {
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    const traffic = pictureTraffic(page);
    await page.goto(`${fixture.origin}/settings/cameras`);
    const still = settingsRow(page, A).locator('[data-camera-still]');
    await expect(still).toHaveAttribute('data-camera-still', 'picture', { timeout: 30_000 });
    await expect(still).toHaveAttribute('data-picture-from', 'frame');
    // The picture is the camera's frame, decoded at the camera's proportions (16:9 by default). Only its size is read.
    const image = await still.locator('img:not(.waiting)').evaluate(async (img: HTMLImageElement) => {
      await img.decode();
      return { path: new URL(img.src).pathname, width: img.naturalWidth, height: img.naturalHeight };
    });
    expect(image.path).toBe(`/v0/cameras/${A}/frame`);
    expect(image.width).toBeGreaterThan(0);
    expect(Math.abs(image.width / image.height - 16 / 9)).toBeLessThan(0.02);
    const served = traffic.frames.filter((frame) => frame.status === 200);
    expect(served.length).toBeGreaterThanOrEqual(1);
    const last = served.at(-1)!;
    expect(last.type).toBe('image/webp');
    // Never kept by the browser: each look asks the server, which decodes each key picture once.
    expect(last.cache).toBe('no-store');
    expect(Math.abs(Date.now() * 1000 - last.atUs)).toBeLessThan(10_000_000);
    // No stored still was asked for: the frame is the picture.
    expect(traffic.asked.filter((kind) => kind !== 'frame')).toEqual([]);
    await policy('the list');
  });

  /** How the frame requests are answered in turn, the last answer repeated: a stand-in picture, a 409, a failure, or held. */
  type Answer = 'picture' | 409 | 'error' | 'hold';
  /**
   * Answers every frame request with `answers` in turn (a generated grey still for a picture); counts them, keeps the
   * held, and adds each request failed on purpose to `allowed` (the console watch's allowances, `failedOnPurpose`).
   */
  async function frameAnswers(page: Page, answers: readonly Answer[], allowed: RegExp[] = []) {
    const still = greyStill();
    const state = { asked: 0, held: [] as Route[] };
    await page.route(CAMERA_PICTURE, async (route) => {
      const answer = answers[Math.min(state.asked, answers.length - 1)];
      state.asked++;
      if (answer === 'picture') return route.fulfill(standInPicture(still));
      if (answer === 409) {
        return route.fulfill({ status: 409, contentType: 'application/json', headers: { 'Cache-Control': 'no-store' },
          body: JSON.stringify({ code: 'no_frame', message: 'No frame of this camera is available.' }) });
      }
      if (answer === 'error') {
        allowed.push(failedOnPurpose(route.request().url()));
        return route.abort('failed');
      }
      state.held.push(route);
    });
    return state;
  }

  /** The Cameras list, with camera A's thumbnail showing a picture; `clock` installs the page's fake clock first. */
  async function listWithPicture(context: BrowserContext, page: Page, clock = false) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    if (clock) await page.clock.install();
    await page.goto(`${fixture.origin}/settings/cameras`);
    const still = settingsRow(page, A).locator('[data-camera-still]');
    await expect(still).toHaveAttribute('data-camera-still', 'picture', { timeout: 30_000 });
    return still;
  }

  /** No picture in sight in `still`, and its words. */
  async function expectNoPicture(still: ReturnType<Page['locator']>, words: string) {
    await expect(still).toHaveAttribute('data-camera-still', 'empty');
    await expect(still.locator('img:not(.waiting)')).toHaveCount(0);
    for (const image of await still.locator('img').all()) await expect(image).toBeHidden();
    await expect(still.locator('[data-still-empty]')).toHaveText(words);
  }

  test('a refresh still loading is given up after 8 s, its picture goes when its trust runs out (25 s), and a late answer shows nothing', async ({ context, page }) => {
    test.setTimeout(90_000);
    const allowed: RegExp[] = [];
    const policy = await watch(page, allowed);
    const frames = await frameAnswers(page, ['picture', 'hold', 'picture'], allowed);
    const still = await listWithPicture(context, page, true);
    // The list refreshes every 10 s: the next look loads out of sight beside the shown picture, which stays.
    await page.clock.runFor(10_500);
    await expect.poll(() => frames.asked).toBe(2);
    await expect(still).toHaveAttribute('data-camera-still', 'picture');
    await expect(still.locator('img.waiting')).toHaveCount(1);
    await expect(still.locator('img:not(.waiting)')).toBeVisible();
    // 8 s on, the look is given up; the shown picture stays until its trust runs out.
    await page.clock.runFor(8_000);
    await expect(still.locator('img.waiting')).toHaveCount(0);
    await expect(still).toHaveAttribute('data-camera-still', 'picture');
    // 25 s after it was shown, the picture goes, and the box says why.
    await page.clock.runFor(7_000);
    await expectNoPicture(still, 'No recent picture.');
    // The given-up look's answer arrives now: it shows nothing, and starts no trust window.
    for (const route of frames.held.splice(0)) {
      allowed.push(failedOnPurpose(route.request().url()));
      await route.fulfill(standInPicture(greyStill())).catch(() => undefined);
    }
    await page.waitForTimeout(500);
    await expectNoPicture(still, 'No recent picture.');
    expect(frames.asked).toBe(2);
    // The next look follows 10 s after the one given up, and its picture is shown.
    await page.clock.runFor(3_500);
    await expect.poll(() => frames.asked).toBe(3);
    await expect(still).toHaveAttribute('data-camera-still', 'picture');
    await expect(still.locator('img:not(.waiting)')).toBeVisible();
    await policy('a held refresh');
  });

  test('a refresh without a frame (409) or that fails takes the shown picture away at once', async ({ context, page }) => {
    test.setTimeout(90_000);
    const allowed: RegExp[] = [];
    const policy = await watch(page, allowed);
    const frames = await frameAnswers(page, ['picture', 409, 'picture', 'error'], allowed);
    const still = await listWithPicture(context, page, true);
    await page.clock.runFor(10_500);
    await expect.poll(() => frames.asked).toBe(2);
    await expectNoPicture(still, 'No picture yet.');
    // The next look has a frame again, and a network error after it leaves nothing either.
    await page.clock.runFor(10_500);
    await expect.poll(() => frames.asked).toBe(3);
    await expect(still).toHaveAttribute('data-camera-still', 'picture');
    await page.clock.runFor(10_500);
    await expect.poll(() => frames.asked).toBe(4);
    await expectNoPicture(still, 'No picture yet.');
    await policy('a 409 and a network error');
  });

  test('a camera set from Active to Disabled loses its shown picture at once', async ({ context, page }) => {
    test.setTimeout(120_000);
    const policy = await watch(page);
    await frameAnswers(page, ['picture']);
    const still = await listWithPicture(context, page);
    try {
      await fixture.setCameraState(A, 'disabled');
      await expectNoPicture(still, 'No picture while the camera is disabled.');
    } finally {
      await fixture.setCameraState(A, 'active');
    }
    await expect(still).toHaveAttribute('data-camera-still', 'picture', { timeout: 45_000 });
    await policy('Active to Disabled');
  });

  test('no picture is kept while the server can’t be reached or the tab is hidden', async ({ context, page }) => {
    test.setTimeout(120_000);
    const policy = await watch(page, [/WebSocket/]);
    await frameAnswers(page, ['picture']);
    // The event connection can be dropped and kept down.
    let down = false;
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (down) return void ws.close({ code: 1011, reason: 'down' });
      ws.connectToServer();
      sockets.push(ws);
    });
    const still = await listWithPicture(context, page);
    down = true;
    for (const ws of sockets.splice(0)) await ws.close({ code: 1011, reason: 'down' });
    await expectNoPicture(still, 'No picture while the server can’t be reached.');
    down = false;
    await expect(still).toHaveAttribute('data-camera-still', 'picture', { timeout: 45_000 });
    // The tab is hidden: the picture goes until it is shown again.
    const shownAs = (hidden: boolean) => page.evaluate((hidden) => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (hidden ? 'hidden' : 'visible') });
      document.dispatchEvent(new Event('visibilitychange'));
    }, hidden);
    await shownAs(true);
    await expectNoPicture(still, 'Paused while the page is hidden.');
    await shownAs(false);
    await expect(still).toHaveAttribute('data-camera-still', 'picture', { timeout: 20_000 });
    await policy('a dropped connection and a hidden tab');
  });

  test('a camera that stops sending shows why instead of its last picture, and a Disabled one says so', async ({ context, page }) => {
    test.setTimeout(150_000);
    const source = await fixture.separateSource();
    const camera = await fixture.addCamera('Stopping', source.endpoints);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/cameras/${camera.id}`);
    const stills = page.locator(`[data-still-of="${camera.id}"]`);
    await expect(stills.first()).toHaveAttribute('data-camera-still', 'picture', { timeout: 45_000 });
    // The camera stops: within a few refreshes every picture of it is the empty frame, saying why.
    await source.stop();
    await expect(page.locator(`[data-still-of="${camera.id}"][data-camera-still="picture"]`)).toHaveCount(0, { timeout: 45_000 });
    await expect(stills.first().locator('[data-still-empty]')).toHaveText('The camera isn’t sending pictures.', { timeout: 45_000 });
    // No older picture is left in sight (the next look loads out of sight until it has a frame).
    for (const image of await stills.locator('img').all()) await expect(image).toBeHidden();
    // Disabled: no frame is asked for, and the words say why.
    await fixture.setCameraState(camera.id, 'disabled');
    await expect(stills.first().locator('[data-still-empty]')).toHaveText('No picture while the camera is disabled.', { timeout: 20_000 });
    await policy('the stopped camera');
  });
});
