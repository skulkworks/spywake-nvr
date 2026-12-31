import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page, type Request } from '@playwright/test';
import type { AnalysisSettings, EffectiveAnalysis, Item_for_AnalysisSettings, Item_for_CameraAnalysis } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, standInPicture } from './sample-stills';

// Settings → Detection and a camera's Events group,
// in Chrome and WebKit, against the fixture server built with its test hooks and its two fake detector packages
// (fake@1 and fake@2). Every context goes through useLoopbackApp before its first page, so nothing outside 127.0.0.1 is
// contacted. Nothing here saves or attaches a picture of a camera: assertions read attributes, text, the requests the
// page sends and the server's answers. The screenshots (only with SW_DETECTION_SHOTS=1) answer every picture
// request with a generated grey still, so no camera's picture is in them.

type TestWindow = Window & { __cspViolations?: string[] };

/** Content-policy violations, `<style>` elements, page errors and console errors (none expected unless `allowed`). */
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

/**
 * The mirror's snapshot and events, passed through, with the test able to put in entries of its own: a camera's health
 * with another analysis state (`health`), or any entry it read (`upsert`), as a transaction that follows the page's
 * cursor (which then runs ahead of the server's: reload the page before relying on the server's own events again).
 * The server's own Behind needs its picture loop to stall while video keeps arriving, which a test can't ask of it
 * without a server hook; a slow detector (delayAnalysis) is not Behind, since pictures keep going through.
 */
async function mirrorTap(page: Page) {
  type Item = { id: string; version: number; resource: { kind: string; data: Record<string, unknown> & { analysis?: Record<string, unknown> } } };
  let cursor: { generation: string; revision: number } | null = null;
  const entries = new Map<string, Item>();
  const keep = (item: Item) => entries.set(`${item.resource.kind}:${item.id}`, item);
  let toPage: ((message: string) => void) | null = null;
  await page.route('**/v0/snapshot*', async (route) => {
    const response = await route.fetch();
    const body = await response.json() as { generation: string; revision: number; items: Item[] };
    cursor = { generation: body.generation, revision: body.revision };
    for (const item of body.items) keep(item);
    await route.fulfill({ response, json: body });
  });
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (typeof message === 'string') {
        const event = JSON.parse(message) as { type: string; generation: string; revision: number; changes?: { op: string; entry?: Item }[] };
        if (event.type === 'transaction' && (!cursor || event.revision > cursor.revision)) cursor = { generation: event.generation, revision: event.revision };
        for (const change of event.changes ?? []) if (change.entry) keep(change.entry);
      }
      ws.send(message);
    });
    toPage = (message) => ws.send(message);
  });
  const tell = (entry: Item) => {
    if (!cursor || !toPage) throw new Error('The mirror hasn’t started.');
    const now = cursor;
    cursor = { generation: now.generation, revision: now.revision + 1 };
    toPage(JSON.stringify({ type: 'transaction', generation: now.generation, previous: now.revision, revision: now.revision + 1, changes: [{ op: 'upsert', entry }] }));
  };
  const last = (kind: string, id?: string) => {
    const entry = id === undefined ? [...entries.values()].find((each) => each.resource.kind === kind) : entries.get(`${kind}:${id}`);
    if (!entry) throw new Error(`No ${kind} entry yet.`);
    return entry;
  };
  const health = (id: string, analysis: Record<string, unknown>) => {
    const entry = last('health', id);
    if (!entry.resource.data.analysis) throw new Error('No analysis health for the camera yet.');
    tell({ ...entry, resource: { ...entry.resource, data: { ...entry.resource.data, analysis: { ...entry.resource.data.analysis, ...analysis } } } });
  };
  return {
    /** The last entry of `kind` (and `id`) the page was given. */
    last,
    /** Tells the page `entry`, as the server would. */
    upsert: tell,
    /** The camera's last health again, with these analysis fields in place. */
    health,
    behind(id: string, extra: Record<string, unknown> = {}) { health(id, { state: 'behind', ...extra }); },
    /** The server's last health for the camera again, as it was. */
    restore(id: string) { tell(last('health', id)); },
  };
}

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

/**
 * The server takes at most five redemptions a minute from one address: every one this file makes waits here until it
 * fits, counted over the last minute and a little more.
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

const path = (request: Request) => new URL(request.url()).pathname;
const isPut = (request: Request, where: string) => request.method() === 'PUT' && path(request) === '/v0' + where;
/** The next PUT the page sends to `where` (such as `/analysis`). */
const putTo = (page: Page, where: string) => page.waitForRequest((request) => isPut(request, where));
/** Every PUT the page sends to `where` from now on, with its answer's status once it has one. */
function puts(page: Page, where: string) {
  const sent: { request: Request; status: number | null }[] = [];
  page.on('request', (request) => { if (isPut(request, where)) sent.push({ request, status: null }); });
  page.on('response', (response) => {
    const entry = sent.find((each) => each.request === response.request());
    if (entry) entry.status = response.status();
  });
  return sent;
}

/** Counts the page's reads of /session from now on: an access check after a 403 reads it. */
function sessionReads(page: Page) {
  const reads = { count: 0 };
  page.on('request', (request) => { if (path(request) === '/v0/session') reads.count++; });
  return reads;
}
const row = (page: Page, id: string, group?: string) => page.locator(`${group ? `[data-settings-group="${group}"] ` : ''}[data-settings-row="${id}"]`);
const control = (page: Page, name: string, group?: string) => page.locator(`${group ? `[data-settings-group="${group}"] ` : ''}[data-analysis-control="${name}"]`);
const detectionLink = (page: Page) => page.locator('nav[data-settings-nav] a[data-settings-link="detection"]');

/** The Events rows and the keys each one's source is read from. */
const SOURCED = [
  ['detect', ['enabled']], ['schedule', ['schedule']], ['stills', ['preview', 'preview_every_us']],
  ['records', ['record_classes', 'motion_records']], ['motion-notifies', ['motion_notifies']],
] as const;
/** The Starts a recording picker's chip `key` (`any`, a class code, `motion`), opening the picker first if it is closed. */
async function pressRecord(page: Page, key: string, group?: string) {
  const scope = group ? page.locator(`[data-settings-group="${group}"]`) : page;
  const panel = scope.locator('[data-record-panel]');
  if (!(await panel.isVisible())) await control(page, 'records', group).click();
  await panel.locator(`[data-record-class="${key}"]`).click();
}

test.describe('settings detection', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let A: string, B: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    await redemption();
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    await redemption();
    admin = await fixture.sessionCookie();
    [A, B] = fixture.cameras.map((camera) => camera.id);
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

  const analysis = async () => (await fixture.api<Item_for_AnalysisSettings>('GET', '/analysis')).value.value;
  /** Sets the defaults' `record_classes`, as the page's own PUT does, with its opt-in. */
  async function setRecordClasses(record: readonly number[] | null) {
    const current = await fixture.api<Item_for_AnalysisSettings>('GET', '/analysis');
    const { models: _models, ...value } = current.value.value;
    const body = { ...value, defaults: { ...value.defaults, record_classes: record } };
    await fixture.api('PUT', '/analysis?fields=preview,record_classes', body, { 'If-Match': current.etag ?? '' });
  }
  async function putAnalysis(change: (value: AnalysisSettings) => AnalysisSettings) {
    const current = await fixture.api<Item_for_AnalysisSettings>('GET', '/analysis');
    const { models: _models, ...value } = current.value.value;
    await fixture.api('PUT', '/analysis?fields=preview', change(value as AnalysisSettings), { 'If-Match': current.etag ?? '' });
  }
  const own = async (id: string) => (await fixture.api<Item_for_CameraAnalysis>('GET', `/cameras/${id}/analysis`)).value.value as Record<string, unknown>;
  async function putOwn(id: string, value: Record<string, unknown>) {
    const current = await fixture.api<Item_for_CameraAnalysis>('GET', `/cameras/${id}/analysis`);
    await fixture.api('PUT', `/cameras/${id}/analysis?fields=preview,record_classes`, value, { 'If-Match': current.etag ?? '' });
  }
  const effective = async (id: string) => (await fixture.api<EffectiveAnalysis>('GET', `/cameras/${id}/analysis/effective`)).value;
  const health = async (id: string) => (await fixture.api<{ value: { analysis?: { state: string; model?: string | null } } }>('GET', `/cameras/${id}/health`)).value.value.analysis;

  test('Detection: the detector, the defaults for every camera, and a change sent with If-Match and the stills opt-in', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    expect(start.models!.map((model) => `${model.name}@${model.version}`)).toEqual(['fake@1', 'fake@2']);

    await page.goto(`${fixture.origin}/settings/detection`);
    await expect(page.getByRole('heading', { level: 1, name: 'Detection' })).toBeVisible();
    await expect(page.locator('[data-detection-page]')).not.toHaveAttribute('data-no-model');
    // Model: the installed packages, by name and version since both are called "fake", the chosen one selected.
    const model = control(page, 'model');
    await expect(model.locator('option')).toHaveText(['fake · version 1 · MIT licence', 'fake · version 2 · MIT licence']);
    await expect(model).toHaveValue(start.detector.model ?? 'fake@1');
    // Its help line says what the menu doesn't, never the menu's text again.
    await expect(row(page, 'model').locator('.help')).toHaveText('Finds people, vehicles and animals. It runs on the server’s computer.');
    // Now: running on both cameras, with the dot; nothing for the sidebar.
    await expect(page.locator('[data-detector-now]')).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });
    await expect(row(page, 'now')).toContainText('On 2 cameras');
    await expect(detectionLink(page).locator('[data-attention-dot]')).toHaveCount(0);

    // The defaults' rows carry no source: they are the defaults.
    for (const [id] of SOURCED) await expect(row(page, id, 'defaults')).toBeVisible();
    await expect(page.locator('[data-settings-group="defaults"] [data-source]')).toHaveCount(0);
    await expect(row(page, 'stills', 'defaults')).toContainText('for each camera');
    await expect(row(page, 'advanced', 'defaults')).toHaveAttribute('href', '/settings/detection/advanced');
    await expect(page.locator('[data-own-none]')).toHaveText('Every camera follows these defaults.');

    // How often to look: one PUT of /analysis with the stills opt-in, against the version the page saw, no `models`.
    const etag = (await fixture.api('GET', '/analysis')).etag;
    const sent = putTo(page, '/analysis');
    await control(page, 'schedule', 'defaults').selectOption('gate');
    const put = await sent;
    expect(new URL(put.url()).search).toBe('?fields=preview,record_classes,timed_stills');
    expect(put.headers()['if-match']).toBe(etag);
    const body = put.postDataJSON() as Record<string, unknown> & { defaults: Record<string, unknown> };
    expect(Object.keys(body).sort()).toEqual(['defaults', 'detector', 'preview_max_bytes', 'timed_stills_max_bytes']);
    expect(body.defaults.schedule).toBe('gate');
    expect(body.defaults.preview_every_us).toBe(start.defaults.preview_every_us);
    await expect.poll(async () => (await analysis()).defaults.schedule).toBe('gate');
    await expect(row(page, 'schedule', 'defaults').locator('[data-row-line]')).toHaveCount(0);

    // Runs on: one field of the detector.
    const compute = putTo(page, '/analysis');
    await page.locator('[data-analysis-control="compute"] label', { hasText: 'GPU' }).click();
    expect(((await compute).postDataJSON() as AnalysisSettings).detector.compute).toBe('gpu');
    await expect.poll(async () => (await analysis()).detector.compute).toBe('gpu');

    // The defaults' Advanced detection, with the restart line for the defaults.
    await row(page, 'advanced', 'defaults').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/detection/advanced`);
    await expect(page.getByRole('heading', { level: 1, name: 'Advanced detection' })).toBeVisible();
    await expect(row(page, 'source').locator('[data-row-line="info"]')).toHaveText('Detection restarts on every camera that follows the defaults when you change this.');
    await expect(row(page, 'aspect').locator('[data-row-line="info"]')).toHaveText('Detection restarts on every camera that follows the defaults when you change this.');
    await expect(control(page, 'schedule').locator('option')).toHaveCount(7);
    await policy('Detection');
    await putAnalysis((value) => ({ ...value, detector: { ...value.detector, compute: start.detector.compute }, defaults: { ...value.defaults, schedule: start.defaults.schedule } }));
  });

  test('the model change asks first: Cancel sends nothing, Change Model sends one PUT of the model', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const sent = puts(page, '/analysis');
    const start = await analysis();
    const from = start.detector.model ?? 'fake@1';
    const to = from === 'fake@1' ? 'fake@2' : 'fake@1';
    await page.goto(`${fixture.origin}/settings/detection`);
    const model = control(page, 'model');
    await expect(model).toHaveValue(from);

    await model.selectOption(to);
    const dialog = page.locator('[data-settings-dialog]');
    await expect(dialog).toContainText(`Change the detector to fake version ${to.slice(-1)}?`);
    await expect(dialog).toContainText('Detection restarts on every camera. Events going on end, and past events keep what was found.');
    // Until it is confirmed the select still shows the model in use.
    await expect(model).toHaveValue(from);
    await dialog.locator('[data-dialog-cancel]').click();
    await expect(dialog).toHaveCount(0);
    await page.waitForTimeout(300);
    expect(sent).toEqual([]);
    expect((await analysis()).detector.model).toBe(start.detector.model);

    await model.selectOption(to);
    const put = putTo(page, '/analysis');
    await dialog.locator('[data-confirm]').click();
    const body = (await put).postDataJSON() as AnalysisSettings;
    expect(body.detector.model).toBe(to);
    expect(body).not.toHaveProperty('models');
    await expect.poll(async () => (await analysis()).detector.model).toBe(to);
    await expect(model).toHaveValue(to);
    expect(sent.length).toBe(1);
    // The cameras run on the new model.
    await expect.poll(async () => (await health(A))?.model, { timeout: 30_000 }).toBe(to);
    await policy('the model change');

    const back = putTo(page, '/analysis');
    await model.selectOption(from);
    await dialog.locator('[data-confirm]').click();
    await back;
    await expect.poll(async () => (await analysis()).detector.model).toBe(from);
  });

  test('a camera’s Events rows carry the sources the server’s effective view gives; Use default and Use Defaults remove them', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await putOwn(B, { schedule: 'always-10', motion_records: true });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(page.locator('[data-settings-group="events"] [data-coming-later]')).toHaveCount(0);
      const view = await effective(B);
      expect(view.sources.schedule).toBe('camera');
      for (const [id, keys] of SOURCED) {
        const expected = keys.some((key) => view.sources[key] === 'camera') ? 'own' : 'default';
        await expect(row(page, id, 'events').locator('[data-source]'), id).toHaveAttribute('data-source', expected);
      }
      await expect(control(page, 'schedule', 'events')).toHaveValue('always-10');
      await expect(control(page, 'records', 'events')).toHaveText(/plain motion$/);
      await expect(row(page, 'advanced', 'events')).toHaveAttribute('href', `/settings/cameras/${B}/detection`);

      // Use default on one row: one PUT of the camera's own values without that key.
      const sent = putTo(page, `/cameras/${B}/analysis`);
      await row(page, 'schedule', 'events').locator('[data-use-default]').click();
      expect((await sent).postDataJSON()).toEqual({ motion_records: true });
      await expect.poll(() => own(B)).toEqual({ motion_records: true });
      await expect(row(page, 'schedule', 'events').locator('[data-source]')).toHaveAttribute('data-source', 'default');

      // Detection lists it with what it sets; Use Defaults asks, listing the values that go, then removes them all.
      await page.goto(`${fixture.origin}/settings/detection`);
      const listed = page.locator(`[data-own-camera="${B}"]`);
      await expect(listed).toContainText('Camera 2');
      // Said as the Starts a recording row says it.
      await expect(listed.locator('[data-own-words]')).toHaveText(/^Starts a recording: .*plain motion$/);
      await expect(page.locator('[data-own-camera]')).toHaveCount(1);
      await listed.locator('[data-use-defaults]').click();
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog).toContainText('Use the defaults for Camera 2’s detection?');
      await expect(dialog.locator('[data-use-defaults-list] li')).toHaveCount(1);
      const reset = putTo(page, `/cameras/${B}/analysis`);
      await dialog.locator('[data-confirm]').click();
      expect((await reset).postDataJSON()).toEqual({});
      await expect.poll(() => own(B)).toEqual({});
      await expect(page.locator('[data-own-none]')).toBeVisible();
      await policy('sources');
    } finally {
      await putOwn(B, {});
    }
  });

  test('Stills: the mixed source line; leaving Off is one PUT of both; Use default removes both', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const defaults = (await analysis()).defaults;
    expect(defaults.preview).toBe(true);
    // Its own cadence, the defaults' on.
    await putOwn(A, { preview_every_us: 30_000_000 });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const stills = row(page, 'stills', 'events');
      await expect(stills).toContainText('On from Defaults; every 30 s for this camera.');
      await expect(stills.locator('[data-source]')).toHaveAttribute('data-source', 'own');
      await expect(control(page, 'stills', 'events')).toHaveValue('30000000');

      // Off: the switch of its own; the cadence it had stays.
      const off = putTo(page, `/cameras/${A}/analysis`);
      await control(page, 'stills', 'events').selectOption('off');
      expect((await off).postDataJSON()).toEqual({ preview: false, preview_every_us: 30_000_000 });
      await expect.poll(() => own(A)).toEqual({ preview: false, preview_every_us: 30_000_000 });

      // Leaving Off for a minute: one PUT carrying both, with the opt-in.
      const sent = puts(page, `/cameras/${A}/analysis`);
      const on = putTo(page, `/cameras/${A}/analysis`);
      await control(page, 'stills', 'events').selectOption('60000000');
      const put = await on;
      expect(new URL(put.url()).search).toBe('?fields=preview,record_classes');
      expect(put.postDataJSON()).toEqual({ preview: true, preview_every_us: 60_000_000 });
      await expect.poll(() => own(A)).toEqual({ preview: true, preview_every_us: 60_000_000 });
      await page.waitForTimeout(300);
      expect(sent.length).toBe(1);
      const view = await effective(A);
      expect(view.values.preview).toBe(true);
      expect(view.values.preview_every_us).toBe(60_000_000);

      // Use default removes both keys.
      const reset = putTo(page, `/cameras/${A}/analysis`);
      await stills.locator('[data-use-default]').click();
      expect((await reset).postDataJSON()).toEqual({});
      await expect.poll(() => own(A)).toEqual({});
      await expect(stills.locator('[data-source]')).toHaveAttribute('data-source', 'default');
      await policy('stills');
    } finally {
      await putOwn(A, {});
    }
  });

  test('a camera’s Advanced detection: the restart line on the stream and the proportions; a change is the camera’s own', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      await row(page, 'advanced', 'events').click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${A}/detection`);
      await expect(page.getByRole('heading', { level: 1, name: 'Advanced detection' })).toBeVisible();
      for (const id of ['source', 'aspect']) {
        await expect(row(page, id).locator('[data-row-line="info"]'), id).toHaveText('Detection on this camera restarts when you change this.');
      }
      await expect(row(page, 'mask-overlays').locator('[data-row-line]')).toHaveCount(0);

      const sent = putTo(page, `/cameras/${A}/analysis`);
      await control(page, 'display_aspect').selectOption('4:3');
      expect((await sent).postDataJSON()).toEqual({ display_aspect: '4:3' });
      await expect.poll(async () => (await effective(A)).values.display_aspect).toBe('4:3');
      await expect(row(page, 'aspect').locator('[data-source]')).toHaveAttribute('data-source', 'own');
      // The line stays: another change restarts detection again.
      await expect(row(page, 'aspect').locator('[data-row-line="info"]')).toBeVisible();

      const stream = putTo(page, `/cameras/${A}/analysis`);
      await control(page, 'source').selectOption('main');
      expect((await stream).postDataJSON()).toEqual({ display_aspect: '4:3', source: 'main' });
      await expect.poll(() => own(A)).toEqual({ display_aspect: '4:3', source: 'main' });
      // Detection restarts on the camera and runs again.
      await expect.poll(async () => (await health(A))?.state, { timeout: 30_000 }).toBe('running');
      await policy('advanced');
    } finally {
      await putOwn(A, {});
    }
  });

  test('Look closer for small things: off at first, saved on the camera, moves it to the main stream and back', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    // The stream analysed is not in the health by name, but with separate views the other one carries a warning: its boxes
    // don't fit. So the warning says which stream the server really looks at.
    const analysed = async () => {
      const { value } = await fixture.api<{ value: { streams: Record<'main' | 'sub', { warnings: string[] }> } }>('GET', `/cameras/${A}/health`);
      const unaligned = (stream: 'main' | 'sub') => value.value.streams[stream].warnings.includes('overlays_unaligned');
      return unaligned('sub') === unaligned('main') ? 'unknown' : unaligned('sub') ? 'main' : 'sub';
    };
    try {
      await putOwn(A, { overlay_view: 'separate' });
      await expect.poll(analysed, { timeout: 30_000 }).toBe('sub');
      await page.goto(`${fixture.origin}/settings/cameras/${A}/detection`);
      const closer = control(page, 'detail_tiles');
      await expect(closer).toHaveValue('0');
      await expect(closer.locator('option')).toHaveText(['Off', '1 close-up', '2 close-ups', '3 close-ups', '4 close-ups']);
      await expect(row(page, 'detail-tiles')).toContainText('Each close-up costs as much detector work as looking at the whole picture');

      const on = putTo(page, `/cameras/${A}/analysis`);
      await closer.selectOption('2');
      expect((await on).postDataJSON()).toEqual({ overlay_view: 'separate', detail_tiles: 2 });
      await expect.poll(async () => (await effective(A)).values.detail_tiles).toBe(2);
      await expect(row(page, 'detail-tiles').locator('[data-source]')).toHaveAttribute('data-source', 'own');
      // The stream chosen stays as it was; its row says what is used meanwhile.
      await expect(control(page, 'source')).toHaveValue('sub');
      await expect(row(page, 'source').locator('[data-row-line="info"]')).toHaveText('Looking closer for small things uses the main stream, whatever is chosen here.');
      await expect.poll(analysed, { timeout: 30_000 }).toBe('main');
      await expect.poll(async () => (await health(A))?.state, { timeout: 30_000 }).toBe('running');

      const off = putTo(page, `/cameras/${A}/analysis`);
      await closer.selectOption('0');
      expect((await off).postDataJSON()).toEqual({ overlay_view: 'separate', detail_tiles: 0 });
      await expect(row(page, 'source').locator('[data-row-line="info"]')).toHaveText('Detection on this camera restarts when you change this.');
      await expect.poll(analysed, { timeout: 30_000 }).toBe('sub');
      await expect.poll(async () => (await health(A))?.state, { timeout: 30_000 }).toBe('running');
      await policy('look closer');
    } finally {
      await putOwn(A, {});
    }
  });

  test('a change against settings changed elsewhere: a 412 through the engine, on the same field and on another', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    const start = await analysis();
    await page.goto(`${fixture.origin}/settings/detection`);
    await expect(control(page, 'schedule', 'defaults')).toHaveValue(start.defaults.schedule);
    try {
      // The same field changed elsewhere, unseen: 412, nothing overwritten, and the row says what happened.
      mirror.hold();
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, schedule: 'always-10' } }));
      const same = puts(page, '/analysis');
      await control(page, 'schedule', 'defaults').selectOption('gate');
      const line = row(page, 'schedule', 'defaults').locator('[data-row-line]');
      await expect(line).toContainText('Changed on another device a moment ago, to always ten a second, so your change to when something moves wasn’t made.');
      await expect(line).toHaveAttribute('data-row-line', 'slow');
      expect(same.map((each) => each.status)).toEqual([412]);
      expect((await analysis()).defaults.schedule).toBe('always-10');
      await expect(control(page, 'schedule', 'defaults')).toHaveValue('always-10');
      mirror.release();

      // Another field changed elsewhere, unseen: 412, then sent again over the new version, and both are kept.
      await page.reload();
      await expect(control(page, 'schedule', 'defaults')).toHaveValue('always-10');
      mirror.hold();
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, compute: 'gpu' } }));
      const other = puts(page, '/analysis');
      await pressRecord(page, 'motion', 'defaults');
      await expect.poll(() => other.map((each) => each.status)).toEqual([412, 200]);
      const now = await analysis();
      expect(now.detector.compute).toBe('gpu');
      expect(now.defaults.motion_records).toBe(!start.defaults.motion_records);
      await expect(row(page, 'records', 'defaults').locator('[data-row-line]')).toHaveCount(0);
      mirror.release();
      await policy('412');
    } finally {
      mirror.release();
      await putAnalysis((value) => ({ ...value, detector: start.detector, defaults: { ...value.defaults, schedule: start.defaults.schedule, motion_records: start.defaults.motion_records } }));
    }
  });

  test('Now and the sidebar: Behind and Slowed down are amber, Unavailable is red, Running has no dot', async ({ context, page }) => {
    test.setTimeout(180_000);
    await open(context, page);
    const policy = await watch(page);
    const mirror = await mirrorTap(page);
    const start = await analysis();
    const from = start.detector.model ?? 'fake@1';
    const to = from === 'fake@1' ? 'fake@2' : 'fake@1';
    await page.goto(`${fixture.origin}/settings/detection`);
    const now = page.locator('[data-detector-now]');
    const dot = detectionLink(page).locator('[data-attention-dot]');
    await expect(now).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });
    await expect(dot).toHaveCount(0);
    try {
      // Camera 1's detector behind: amber, with the camera named (and no delay figure, so none is said).
      mirror.behind(A, { delay_p95_us: null });
      await expect(now).toHaveAttribute('data-detector-now', 'behind');
      await expect(now).toHaveText('Behind');
      await expect(dot).toHaveAttribute('data-attention-dot', 'amber');
      await expect(row(page, 'now')).toContainText('Camera 1 is behind');
      // The detector can't keep up, on every camera alike: said once, with what to do and the figures after it.
      const slowed = { state: 'running', slowed: { since_us: 1_800_000_000_000_000, wanted_per_s: 20, managed_per_s: 12.4 } };
      mirror.health(A, slowed);
      mirror.health(B, slowed);
      await expect(now).toHaveAttribute('data-detector-now', 'slowed');
      await expect(now).toHaveText('Slowed down');
      await expect(dot).toHaveAttribute('data-attention-dot', 'amber');
      await expect(row(page, 'now')).toContainText('Detection is slowed down. The server’s GPU can’t keep up with every camera on fake, so each is checked less often, those with movement first. Choose a smaller model, or turn detection off on some cameras.');
      await expect(row(page, 'now')).toContainText('about 12 of the 20 looks a second they need');
      // A newer version that didn't load as well: its sentence after that one.
      const sentence = `Version 9 of fake didn’t load, so detection stays on ${from.split('@')[1]}.`;
      mirror.health(A, { ...slowed, failed_update: 'fake@9' });
      await expect(row(page, 'now')).toContainText(`turn detection off on some cameras. ${sentence} On`);
      await expect(now).toHaveText('Slowed down');
      // That alone: still Running, with the slowed-down state's amber dot, gone as soon as health drops it.
      const colour = () => now.evaluate((node) => getComputedStyle(node, '::before').backgroundColor);
      const amber = await colour();
      mirror.restore(B);
      mirror.health(A, { state: 'running', slowed: null, failed_update: 'fake@9' });
      await expect(now).toHaveText('Running');
      await expect(row(page, 'now')).toContainText(sentence);
      expect(await colour()).toBe(amber);
      await expect(dot).toHaveAttribute('data-attention-dot', 'amber');
      mirror.health(A, { state: 'running', slowed: null, failed_update: null });
      await expect(row(page, 'now')).not.toContainText('didn’t load');
      expect(await colour()).not.toBe(amber);
      await expect(dot).toHaveCount(0);
      // Its health as the server has it, running: so is Now, with no dot.
      mirror.restore(A);
      await expect(now).toHaveAttribute('data-detector-now', 'running');
      await expect(dot).toHaveCount(0);

      // The transactions the test put in moved the page's cursor ahead of the server's: a reload starts it afresh.
      await page.reload();
      await expect(now).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });

      // A model that fails to load: a model installed and detection on, but no analysis running.
      await fixture.failAnalysisLoad([to]);
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: to } }));
      await expect(now).toHaveAttribute('data-detector-now', 'unavailable', { timeout: 45_000 });
      await expect(now).toHaveText('Unavailable');
      await expect(dot).toHaveAttribute('data-attention-dot', 'red');
      await expect(row(page, 'now')).toContainText('The detector isn’t running');
      // Another page of Settings still shows it in the sidebar.
      await page.goto(`${fixture.origin}/settings/cameras`);
      await expect(dot).toHaveAttribute('data-attention-dot', 'red');
      await policy('Now');
    } finally {
      await fixture.failAnalysisLoad(null);
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: start.detector.model } }));
    }
    await expect.poll(async () => (await health(A))?.state, { timeout: 45_000 }).toBe('running');
  });

  test('a viewer never sees Detection: no sidebar link, and its address lands on This device', async ({ browser }) => {
    test.setTimeout(120_000);
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Viewer', grants: [{ camera_id: A, live: true, playback: true }] });
    await redemption();
    const cookie = await fixture.sessionCookie(viewer);
    const context = await browser.newContext();
    try {
      const page = await context.newPage();
      await open(context, page, { width: 1440, height: 900 }, cookie);
      const policy = await watch(page);
      const sent = puts(page, '/analysis');
      await page.goto(`${fixture.origin}/settings/detection`);
      await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
      await expect(detectionLink(page)).toHaveCount(0);
      await expect(page.locator('[data-analysis-control], [data-detection-page]')).toHaveCount(0);
      await page.goto(`${fixture.origin}/settings/cameras/${A}/detection`);
      await expect(page.locator('[data-analysis-control]')).toHaveCount(0);
      expect(sent).toEqual([]);
      await policy('as a viewer');
    } finally {
      await context.close();
    }
  });

  test('Detection sends an accepted queued change after leaving, and late refusals start no access check', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/403/]);
    const start = await analysis();
    let release: (() => void) | null = null;
    let answered = 0;
    const held = new Promise<void>((done) => { release = done; });
    await page.route('**/v0/analysis*', async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      await held;
      await route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify({ code: 'forbidden', message: 'Not allowed.' }) }).catch(() => {});
      answered++;
    });
    const sent = puts(page, '/analysis');
    await page.goto(`${fixture.origin}/settings/detection`);
    await expect(control(page, 'schedule', 'defaults')).toHaveValue(start.defaults.schedule);
    // A change held at the server, and another queued behind it.
    await control(page, 'schedule', 'defaults').selectOption('gate');
    await expect.poll(() => sent.length).toBe(1);
    await pressRecord(page, 'motion', 'defaults');
    await page.keyboard.press('Escape');
    // Advanced waits while the previous page's accepted changes settle.
    await row(page, 'advanced', 'defaults').click();
    await expect(page).toHaveURL(/\/settings\/detection\/advanced$/);
    await expect(page.getByRole('status', { name: '' }).filter({ hasText: 'Waiting for the previous change' })).toBeVisible();
    const reads = sessionReads(page);
    release!();
    await expect.poll(() => answered).toBe(2);
    await expect(page.locator('[data-settings-unsaved]')).toHaveCount(2);
    expect(sent.length).toBe(2);
    expect(reads.count).toBe(0);
    await expect(page.getByRole('heading', { level: 1, name: 'Advanced detection' })).toBeVisible();
    expect(await analysis()).toEqual(start);
    await policy('the page left');
  });

  test('the model confirm keeps the baseline it opened with: another model meanwhile is a conflict, and Change to asks again', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: 'fake@1' } }));
    const tap = await mirrorTap(page);
    const sent = puts(page, '/analysis');
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      const model = control(page, 'model');
      await expect(model).toHaveValue('fake@1');
      await model.selectOption('fake@2');
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog).toContainText('Change the detector to fake version 2?');
      await expect(dialog.locator('[data-model-replaces]')).toHaveText('It replaces fake version 1.');
      // While the sheet is open another admin's change to a third model reaches the mirror.
      const item = tap.last('analysis') as { id: string; version: number; resource: { kind: string; data: AnalysisSettings } };
      const data = item.resource.data;
      const third = { ...data.models![1], version: '3', package_sha256: '3'.repeat(64) };
      tap.upsert({ ...item, version: item.version + 1, resource: { ...item.resource, data: { ...data, models: [...data.models!, third], detector: { ...data.detector, model: 'fake@3' } } } } as never);
      await expect(model).toHaveValue('fake@3');
      await dialog.locator('[data-confirm]').click();
      const line = row(page, 'model').locator('[data-row-line]');
      await expect(line).toHaveText(/Changed on another device a moment ago, to fake version 3, so your change to fake version 2 wasn’t made\./);
      await page.waitForTimeout(500);
      expect(sent).toEqual([]);
      // Change to asks again, naming the model it now replaces; Cancel sends nothing.
      await line.locator('[data-row-line-action="change-to"]').click();
      await expect(dialog).toContainText('Change the detector to fake version 2?');
      await expect(dialog.locator('[data-model-replaces]')).toHaveText('It replaces fake version 3.');
      await dialog.locator('[data-dialog-cancel]').click();
      await expect(dialog).toHaveCount(0);
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      await policy('the model confirm');
    } finally {
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: start.detector.model } }));
    }
  });

  test('with no model set, a package installed that sorts first while the sheet is open asks again, naming it', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: null } }));
    const tap = await mirrorTap(page);
    const sent = puts(page, '/analysis');
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      const model = control(page, 'model');
      await expect(model).toHaveValue('fake@1');
      await model.selectOption('fake@2');
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog.locator('[data-model-replaces]')).toHaveText('It replaces fake version 1.');
      // A package that sorts first is installed while the sheet is open: with no model set, it is the one in use now.
      const item = tap.last('analysis') as { id: string; version: number; resource: { kind: string; data: AnalysisSettings } };
      const data = item.resource.data;
      const first = { ...data.models![0], name: 'aaa', version: '1', package_sha256: 'a'.repeat(64) };
      tap.upsert({ ...item, version: item.version + 1, resource: { ...item.resource, data: { ...data, models: [first, ...data.models!] } } } as never);
      await expect(model).toHaveValue('aaa@1');
      await dialog.locator('[data-confirm]').click();
      // Asked again, naming the model it now replaces; nothing sent.
      await expect(dialog).toContainText('Change the detector to fake version 2?');
      await expect(dialog.locator('[data-model-replaces]')).toHaveText('It replaces aaa.');
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      await dialog.locator('[data-dialog-cancel]').click();
      await expect(dialog).toHaveCount(0);
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      await policy('the effective model');
    } finally {
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: start.detector.model } }));
    }
  });

  test('a model change that meets a 412 is not made, and its retry confirms again before it is sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const start = await analysis();
    await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: 'fake@1' } }));
    const mirror = await holdableMirror(page);
    const sent = puts(page, '/analysis');
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      const model = control(page, 'model');
      await expect(model).toHaveValue('fake@1');
      await model.selectOption('fake@2');
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog).toContainText('Change the detector to fake version 2?');
      // Another admin changes the model while the page hears nothing of it.
      mirror.hold();
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: null } }));
      await dialog.locator('[data-confirm]').click();
      const line = row(page, 'model').locator('[data-row-line]');
      await expect(line).toContainText('Changed on another device a moment ago');
      expect(sent.map((each) => each.status)).toEqual([412]);
      expect((await analysis()).detector.model ?? null).toBeNull();
      mirror.release();
      // The retry is a new confirmation: nothing is sent until Change Model.
      await line.locator('[data-row-line-action="change-to"]').click();
      await expect(dialog).toContainText('Change the detector to fake version 2?');
      await expect(dialog.locator('[data-model-replaces]')).toHaveText('It replaces fake version 1.');
      await page.waitForTimeout(300);
      expect(sent.length).toBe(1);
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      await expect.poll(async () => (await analysis()).detector.model).toBe('fake@2');
      await policy('the model 412');
    } finally {
      mirror.release();
      await putAnalysis((value) => ({ ...value, detector: { ...value.detector, model: start.detector.model } }));
    }
  });

  test('a cadence chosen over inherited stills writes the switch with it; Use default on Stills is one change of both keys', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    expect((await analysis()).defaults.preview).toBe(true);
    await putOwn(A, {});
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const stills = row(page, 'stills', 'events');
      await expect(stills.locator('[data-source]')).toHaveAttribute('data-source', 'default');
      // From the inherited Every 10 seconds to Every 30 seconds: the camera's choice stands on its own.
      const chose = putTo(page, `/cameras/${A}/analysis`);
      await control(page, 'stills', 'events').selectOption('30000000');
      expect((await chose).postDataJSON()).toEqual({ preview: true, preview_every_us: 30_000_000 });
      await expect.poll(() => own(A)).toEqual({ preview: true, preview_every_us: 30_000_000 });
      // The 2 s line and the day's estimate stay with the source words while stills are on.
      await expect(stills).toContainText('every 2 s while something happens');
      await expect(stills).toContainText('MB a day');

      // Only the cadence its own as the page sees it; another admin turns the camera's stills off unseen.
      await putOwn(A, { preview_every_us: 30_000_000 });
      await expect(stills).toContainText('On from Defaults; every 30 s for this camera.');
      await expect(stills).toContainText('every 2 s while something happens');
      mirror.hold();
      await putOwn(A, { preview_every_us: 30_000_000, preview: false });
      const sent = puts(page, `/cameras/${A}/analysis`);
      await stills.locator('[data-use-default]').click();
      // Both keys in one change: the change made elsewhere is reviewed, never cleared unseen.
      await expect(stills.locator('[data-row-line]')).toContainText('Changed on another device');
      await page.waitForTimeout(300);
      expect(sent.map((each) => each.status)).toEqual([412]);
      expect(await own(A)).toEqual({ preview_every_us: 30_000_000, preview: false });
      mirror.release();
      await policy('stills');
    } finally {
      mirror.release();
      await putOwn(A, {});
    }
  });

  test('a Stills change that meets a change made elsewhere is reviewed with the values now and yours, then sent from them', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    await putOwn(A, { preview: false });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const stills = row(page, 'stills', 'events');
      await expect(control(page, 'stills', 'events')).toHaveValue('off');
      mirror.hold();
      await putOwn(A, { preview: false, schedule: 'gate' });
      const sent = puts(page, `/cameras/${A}/analysis`);
      await control(page, 'stills', 'events').selectOption('60000000');
      const line = stills.locator('[data-row-line]');
      await expect(line).toContainText('Changed on another device while you were editing.');
      expect(sent.map((each) => each.status)).toEqual([412]);
      await expect(line.locator('[data-row-line-action="change-to"]')).toHaveCount(0);
      mirror.release();
      await line.locator('[data-row-line-action="review"]').click();
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog.locator('[data-review-row="stills"]')).toContainText('Now: Off');
      await expect(dialog.locator('[data-review-row="stills"]')).toContainText('Yours: Every 60 seconds');
      await page.waitForTimeout(300);
      expect(sent.length).toBe(1);
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      await expect.poll(() => own(A)).toEqual({ preview: true, preview_every_us: 60_000_000, schedule: 'gate' });
      await expect(line).toHaveCount(0);
      await policy('the stills review');
    } finally {
      mirror.release();
      await putOwn(A, {});
    }
  });

  test('a Stills choice whose inherited cadence moved is reviewed, and Use Yours asks again if it moves once more', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    const setCadence = (every: number) => putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, preview: true, preview_every_us: every } }));
    await setCadence(10_000_000);
    await putOwn(A, {});
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const stills = row(page, 'stills', 'events');
      const select = control(page, 'stills', 'events');
      await expect(select).toHaveValue('10000000');
      await select.focus();
      // The inherited cadence moves while the menu is open.
      await setCadence(30_000_000);
      await expect(select).toHaveValue('30000000');
      const sent = puts(page, `/cameras/${A}/analysis`);
      await select.selectOption('60000000');
      const line = stills.locator('[data-row-line]');
      await expect(line).toContainText('Changed on another device while you were editing.');
      await expect(line.locator('[data-row-line-action="change-to"]')).toHaveCount(0);
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      await line.locator('[data-row-line-action="review"]').click();
      const dialog = page.locator('[data-settings-dialog]');
      const review = dialog.locator('[data-review-row="stills"]');
      await expect(review).toContainText('Now: Every 30 seconds');
      await expect(review).toContainText('Yours: Every 60 seconds');
      // It moves once more while the review is open: Use Yours asks again and sends nothing.
      await setCadence(5_000_000);
      await dialog.locator('[data-confirm]').click();
      await expect(line.locator('[data-row-line-action="review"]')).toBeVisible();
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      await line.locator('[data-row-line-action="review"]').click();
      await expect(review).toContainText('Now: Every 5 seconds');
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([200]);
      await expect.poll(() => own(A)).toEqual({ preview: true, preview_every_us: 60_000_000 });
      await policy('a moved cadence reviewed');
    } finally {
      await putOwn(A, {});
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, preview: start.defaults.preview, preview_every_us: start.defaults.preview_every_us } }));
    }
  });

  test('Use Yours on a Stills reset reads the defaults it adopts: moved from 10 s to 30 s while the review is open, it asks again', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const start = await analysis();
    const setCadence = (every: number) => putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, preview: true, preview_every_us: every } }));
    await setCadence(10_000_000);
    const mirror = await holdableMirror(page);
    await putOwn(A, { preview: true, preview_every_us: 60_000_000 });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const stills = row(page, 'stills', 'events');
      await expect(control(page, 'stills', 'events')).toHaveValue('60000000');
      // Another admin gives the camera its own schedule, unseen: the reset meets a 412 and is reviewed.
      mirror.hold();
      await putOwn(A, { preview: true, preview_every_us: 60_000_000, schedule: 'gate' });
      const sent = puts(page, `/cameras/${A}/analysis`);
      await stills.locator('[data-use-default]').click();
      const line = stills.locator('[data-row-line]');
      await expect(line).toContainText('Changed on another device while you were editing.');
      expect(sent.map((each) => each.status)).toEqual([412]);
      mirror.release();
      await line.locator('[data-row-line-action="review"]').click();
      const dialog = page.locator('[data-settings-dialog]');
      const review = dialog.locator('[data-review-row="stills"]');
      await expect(review).toContainText('Now: Every 60 seconds');
      await expect(review).toContainText('Yours: Every 10 seconds');
      // The default cadence moves to 30 s while the review is open: Use Yours asks again, nothing sent.
      await setCadence(30_000_000);
      await dialog.locator('[data-confirm]').click();
      await expect(line.locator('[data-row-line-action="review"]')).toBeVisible();
      await page.waitForTimeout(300);
      expect(sent.map((each) => each.status)).toEqual([412]);
      expect(await own(A)).toEqual({ preview: true, preview_every_us: 60_000_000, schedule: 'gate' });
      await line.locator('[data-row-line-action="review"]').click();
      await expect(review).toContainText('Yours: Every 30 seconds');
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      await expect.poll(() => own(A)).toEqual({ schedule: 'gate' });
      await policy('a reset reviewed with its defaults');
    } finally {
      mirror.release();
      await putOwn(A, {});
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, preview: start.defaults.preview, preview_every_us: start.defaults.preview_every_us } }));
    }
  });

  test('Use Defaults shows each value with the default it takes, and asks again when the camera’s values change meanwhile', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    await putOwn(B, { schedule: 'gate' });
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      await page.locator(`[data-use-defaults="${B}"]`).click();
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog.locator('[data-use-defaults-list] li')).toHaveText(['How often to look: When something moves → About once a second']);
      // Another admin gives the camera its own stream while the sheet is open, unseen.
      mirror.hold();
      await putOwn(B, { schedule: 'gate', source: 'main' });
      const sent = puts(page, `/cameras/${B}/analysis`);
      await dialog.locator('[data-confirm]').click();
      const line = page.locator(`[data-own-camera="${B}"] [data-row-line]`);
      await expect(line).toContainText('Changed on another device while you were editing.');
      expect(sent.map((each) => each.status)).toEqual([412]);
      expect(await own(B)).toEqual({ schedule: 'gate', source: 'main' });
      // The review is the sheet again, with what the camera has now, before the mirror has caught up.
      await line.locator('[data-row-line-action="review"]').click();
      await expect(dialog.locator('[data-use-defaults-list] li')).toHaveText([
        'How often to look: When something moves → About once a second',
        'Stream analysed: The main stream → The sub stream',
      ]);
      mirror.release();
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      await expect.poll(() => own(B)).toEqual({});
      await policy('Use Defaults review');
    } finally {
      mirror.release();
      await putOwn(B, {});
    }
  });

  test('Use Defaults asks again when a default it would take changes while the sheet is open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    await putOwn(B, { schedule: 'gate' });
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      await page.locator(`[data-use-defaults="${B}"]`).click();
      const dialog = page.locator('[data-settings-dialog]');
      await expect(dialog.locator('[data-use-defaults-list] li')).toHaveText(['How often to look: When something moves → About once a second']);
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, schedule: 'steady-2' } }));
      await expect(control(page, 'schedule', 'defaults')).toHaveValue('steady-2');
      const sent = puts(page, `/cameras/${B}/analysis`);
      await dialog.locator('[data-confirm]').click();
      const line = page.locator(`[data-own-camera="${B}"] [data-row-line]`);
      await expect(line).toContainText('Changed on another device while you were editing.');
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      expect(await own(B)).toEqual({ schedule: 'gate' });
      await line.locator('[data-row-line-action="review"]').click();
      await expect(dialog.locator('[data-use-defaults-list] li')).toHaveText(['How often to look: When something moves → About twice a second']);
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => own(B)).toEqual({});
      await policy('a default under Use Defaults');
    } finally {
      await putOwn(B, {});
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, schedule: start.defaults.schedule } }));
    }
  });

  test('Use Defaults reads the defaults it adopts: with the mirror held, the reopened sheet shows the new default and confirming sends what it shows', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const start = await analysis();
    const mirror = await holdableMirror(page);
    await putOwn(B, { schedule: 'gate' });
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      await page.locator(`[data-use-defaults="${B}"]`).click();
      const dialog = page.locator('[data-settings-dialog]');
      const list = dialog.locator('[data-use-defaults-list] li');
      await expect(list).toHaveText(['How often to look: When something moves → About once a second']);
      // Unseen by the page: the default schedule changes, and the camera gets its own stream.
      mirror.hold();
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, schedule: 'steady-2' } }));
      await putOwn(B, { schedule: 'gate', source: 'main' });
      const sent = puts(page, `/cameras/${B}/analysis`);
      await dialog.locator('[data-confirm]').click();
      const line = page.locator(`[data-own-camera="${B}"] [data-row-line]`);
      await expect(line).toContainText('Changed on another device while you were editing.');
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      // The sheet again, with the default as the server has it now.
      await line.locator('[data-row-line-action="review"]').click();
      await expect(list).toHaveText(['How often to look: When something moves → About twice a second']);
      // The camera's own stream comes back with the 412, and the sheet shows it too, still with the new default.
      await dialog.locator('[data-confirm]').click();
      await expect(line).toContainText('Changed on another device while you were editing.');
      expect(sent.map((each) => each.status)).toEqual([412]);
      await line.locator('[data-row-line-action="review"]').click();
      await expect(list).toHaveText([
        'How often to look: When something moves → About twice a second',
        'Stream analysed: The main stream → The sub stream',
      ]);
      await dialog.locator('[data-confirm]').click();
      await expect.poll(() => sent.map((each) => each.status)).toEqual([412, 200]);
      await expect.poll(() => own(B)).toEqual({});
      expect((await analysis()).defaults.schedule).toBe('steady-2');
      await policy('Use Defaults reads its defaults');
    } finally {
      mirror.release();
      await putOwn(B, {});
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, schedule: start.defaults.schedule } }));
    }
  });

  test('an edit starts from what was shown: an inherited 70% moved to 80% while 75 was typed is a conflict, on a camera and on the defaults', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    const setDefault = (iou: number) => putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, duplicate_iou: iou } }));
    await setDefault(0.7);
    await putOwn(A, {});
    try {
      const cameraPuts = puts(page, `/cameras/${A}/analysis`);
      await page.goto(`${fixture.origin}/settings/cameras/${A}/detection`);
      const field = control(page, 'duplicate_iou');
      await expect(field).toHaveValue('70');
      await field.focus();
      // Another admin moves the default the camera inherits while the field is being edited.
      await setDefault(0.8);
      await expect.poll(async () => (await effective(A)).values.duplicate_iou).toBe(0.8);
      await page.waitForTimeout(300);
      await expect(field).toHaveValue('70');
      await field.fill('75');
      await field.blur();
      const line = row(page, 'duplicate-iou').locator('[data-row-line]');
      await expect(line).toHaveText(/Changed on another device a moment ago, to 80%, so your change to 75% wasn’t made\./);
      await page.waitForTimeout(300);
      expect(cameraPuts).toEqual([]);
      expect(await own(A)).toEqual({});

      // The same on the defaults' Advanced page.
      await setDefault(0.7);
      const defaultPuts = puts(page, '/analysis');
      await page.goto(`${fixture.origin}/settings/detection/advanced`);
      await expect(field).toHaveValue('70');
      await field.focus();
      await setDefault(0.8);
      await page.waitForTimeout(500);
      await field.fill('75');
      await field.blur();
      await expect(line).toHaveText(/Changed on another device a moment ago, to 80%, so your change to 75% wasn’t made\./);
      await page.waitForTimeout(300);
      expect(defaultPuts).toEqual([]);
      expect((await analysis()).defaults.duplicate_iou).toBe(0.8);
      await policy('edit baselines');
    } finally {
      await putOwn(A, {});
      await setDefault(start.defaults.duplicate_iou);
    }
  });

  test('any W:H from 1 to 64, thresholds at the precision shown, and each model’s version and licence in its menu', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await putOwn(A, { duplicate_contained: 0.725 });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}/detection`);
      // 72.5% shows as 72.5, and 62.5 saves as 0.625.
      await expect(control(page, 'duplicate_contained')).toHaveValue('72.5');
      const threshold = putTo(page, `/cameras/${A}/analysis`);
      await control(page, 'duplicate_contained').fill('62.5');
      await control(page, 'duplicate_contained').blur();
      expect((await threshold).postDataJSON()).toEqual({ duplicate_contained: 0.625 });
      await expect.poll(() => own(A)).toEqual({ duplicate_contained: 0.625 });

      // Another proportion: Other… takes any W:H with each side 1 to 64.
      await control(page, 'display_aspect').selectOption('other');
      const other = row(page, 'aspect').locator('[data-aspect-other]');
      await other.fill('65:1');
      await other.press('Enter');
      await expect(row(page, 'aspect').locator('[data-row-line]')).toHaveText('Use W:H, each side a whole number from 1 to 64.');
      const aspect = putTo(page, `/cameras/${A}/analysis`);
      await other.fill('64:27');
      await other.press('Enter');
      expect((await aspect).postDataJSON()).toEqual({ duplicate_contained: 0.625, display_aspect: '64:27' });
      await expect.poll(async () => (await effective(A)).values.display_aspect).toBe('64:27');
      await expect(control(page, 'display_aspect')).toHaveValue('64:27');

      // Each package in the menu with its version and licence.
      await page.goto(`${fixture.origin}/settings/detection`);
      await expect(control(page, 'model').locator('option')).toHaveText(['fake · version 1 · MIT licence', 'fake · version 2 · MIT licence']);
      await policy('inputs');
    } finally {
      await putOwn(A, {});
    }
  });

  test('Now tells Off, Starting and Waiting (no dot) from Behind with its delay', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    const tap = await mirrorTap(page);
    await page.goto(`${fixture.origin}/settings/detection`);
    const now = page.locator('[data-detector-now]');
    const dot = detectionLink(page).locator('[data-attention-dot]');
    await expect(now).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });
    try {
      // Starting and Waiting: neutral, nothing in the sidebar.
      tap.health(A, { state: 'starting' });
      tap.health(B, { state: 'starting' });
      await expect(now).toHaveAttribute('data-detector-now', 'starting');
      await expect(now).toHaveText('Starting');
      await expect(dot).toHaveCount(0);
      tap.health(A, { state: 'waiting' });
      await expect(now).toHaveAttribute('data-detector-now', 'waiting');
      await expect(row(page, 'now')).toContainText('Camera 1');
      await expect(dot).toHaveCount(0);
      // Behind, with the delay the server gives.
      tap.health(A, { state: 'behind', delay_p95_us: 2_300_000 });
      tap.restore(B);
      await expect(now).toHaveAttribute('data-detector-now', 'behind');
      await expect(row(page, 'now')).toContainText('Camera 1 is 2.3 s behind');
      await expect(dot).toHaveAttribute('data-attention-dot', 'amber');

      // Off: detection turned off for every camera is no outage.
      await page.reload();
      await expect(now).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, enabled: false } }));
      await expect(now).toHaveAttribute('data-detector-now', 'off', { timeout: 30_000 });
      await expect(row(page, 'now')).toContainText('Detection is turned off on every camera.');
      await expect(dot).toHaveCount(0);
      await policy('Now');
    } finally {
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, enabled: start.defaults.enabled } }));
    }
  });

  test('a threshold with more than two decimals says so under the row and saves nothing', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await putOwn(A, {});
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}/detection`);
      const field = control(page, 'duplicate_contained');
      await expect(field).toHaveValue('90');
      const sent = puts(page, `/cameras/${A}/analysis`);
      await field.fill('72.555');
      await field.blur();
      const line = row(page, 'duplicate-contained').locator('[data-row-line]');
      await expect(line).toHaveText('Use a percentage from 50 to 100, with up to two decimals.');
      await page.waitForTimeout(300);
      expect(sent).toEqual([]);
      expect(await own(A)).toEqual({});
      // Two decimals save exactly, and the line goes.
      const saved = putTo(page, `/cameras/${A}/analysis`);
      await field.fill('72.55');
      await field.blur();
      expect((await saved).postDataJSON()).toEqual({ duplicate_contained: 0.7255 });
      await expect(line).toHaveCount(0);
      await expect.poll(() => own(A)).toEqual({ duplicate_contained: 0.7255 });
      await policy('threshold precision');
    } finally {
      await putOwn(A, {});
    }
  });

  test('Escape in Other… proportions ends the edit and never saves', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await putOwn(A, { display_aspect: '64:27' });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}/detection`);
      await expect(control(page, 'display_aspect')).toHaveValue('64:27');
      const sent = puts(page, `/cameras/${A}/analysis`);
      await control(page, 'display_aspect').selectOption('other');
      const other = row(page, 'aspect').locator('[data-aspect-other]');
      await other.fill('17:19');
      await other.press('Escape');
      await expect(other).toHaveCount(0);
      await page.waitForTimeout(500);
      expect(sent).toEqual([]);
      await expect(control(page, 'display_aspect')).toHaveValue('64:27');
      expect(await own(A)).toEqual({ display_aspect: '64:27' });
      await policy('Escape in Other…');
    } finally {
      await putOwn(A, {});
    }
  });

  test('a pop-up closed without a choice ends its edit; the next opening starts from what is shown then', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    const setDefault = (schedule: string) => putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, schedule } }));
    await setDefault('steady-1');
    await putOwn(A, {});
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const select = control(page, 'schedule', 'events');
      await expect(select).toHaveValue('steady-1');
      // Opened by keyboard and closed with Escape: no choice, and the edit ends.
      await select.focus();
      await page.keyboard.press('Space');
      await page.keyboard.press('Escape');
      await expect(select).toBeFocused();
      // Another admin moves the default the camera follows; the menu shows it.
      await setDefault('steady-2');
      await expect(select).toHaveValue('steady-2');
      // Opened by keyboard again and a choice made: it starts from twice a second, so no conflict.
      const sent = puts(page, `/cameras/${A}/analysis`);
      await page.keyboard.press('Space');
      await select.selectOption('gate');
      await expect(row(page, 'schedule', 'events').locator('[data-row-line]')).toHaveCount(0);
      await expect.poll(() => own(A), { timeout: 5_000 }).toEqual({ schedule: 'gate' });
      expect(sent.map((each) => each.status)).toEqual([200]);
      await policy('cancelled pop-up');
    } finally {
      await putOwn(A, {});
      await setDefault(start.defaults.schedule);
    }
  });

  test('Starts a recording picks the classes and plain motion, on the defaults and as a camera’s own value', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const start = await analysis();
    expect(start.defaults.record_classes ?? null).toBeNull();
    try {
      await page.goto(`${fixture.origin}/settings/detection`);
      // The one row covers both: the old switch for plain motion is gone.
      await expect(row(page, 'motion-records', 'defaults')).toHaveCount(0);
      const button = control(page, 'records', 'defaults');
      await expect(row(page, 'records', 'defaults')).toContainText('Starts a recording');
      await expect(button).toHaveText(start.defaults.motion_records ? 'Anything recognised and plain motion' : 'Anything recognised');

      // Anything recognised shows every class chosen; pressing it is nothing recognised, in one PUT with both opt-ins.
      await button.click();
      const panel = page.locator('[data-settings-group="defaults"] [data-record-panel]');
      await expect(panel.locator('[data-record-class="any"]')).toHaveAttribute('aria-pressed', 'true');
      await expect(panel.locator('[data-record-class="302"]')).toHaveAttribute('aria-pressed', 'true');
      await expect(panel.locator('[data-record-class="0"]')).toHaveCount(0);
      const first = putTo(page, '/analysis');
      await pressRecord(page, 'any', 'defaults');
      const put = await first;
      expect(new URL(put.url()).search).toBe('?fields=preview,record_classes,timed_stills');
      expect(put.postDataJSON().defaults.record_classes).toEqual([]);
      await expect.poll(async () => (await analysis()).defaults.record_classes).toEqual([]);
      if (start.defaults.motion_records) await pressRecord(page, 'motion', 'defaults');
      await expect(button).toHaveText('Nothing recognised');

      // People, then cats: each chip saves at once; the panel stays open until Escape, which puts the focus back.
      await pressRecord(page, '1', 'defaults');
      await expect.poll(async () => (await analysis()).defaults.record_classes).toEqual([1]);
      await pressRecord(page, '302', 'defaults');
      await expect.poll(async () => (await analysis()).defaults.record_classes).toEqual([1, 302]);
      await expect(button).toHaveText('People and cats');
      await page.keyboard.press('Escape');
      await expect(panel).toHaveCount(0);
      await expect(button).toBeFocused();
      expect((await analysis()).defaults.motion_records).toBe(false);

      // A camera inherits it; choosing there makes an own value (null for anything recognised), and Use default removes it.
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const camera = control(page, 'records', 'events');
      await expect(camera).toHaveText('People and cats');
      await expect(row(page, 'records', 'events').locator('[data-source]')).toHaveAttribute('data-source', 'default');
      const own = putTo(page, `/cameras/${A}/analysis`);
      await pressRecord(page, 'any', 'events');
      const sent = await own;
      expect(new URL(sent.url()).search).toBe('?fields=preview,record_classes');
      expect(sent.postDataJSON()).toEqual({ record_classes: null });
      await expect.poll(async () => (await effective(A)).sources.record_classes).toBe('camera');
      await expect(camera).toHaveText('Anything recognised');
      await expect(row(page, 'records', 'events').locator('[data-source]')).toHaveAttribute('data-source', 'own');
      await page.keyboard.press('Escape');
      await row(page, 'records', 'events').locator('[data-use-default]').click();
      await expect.poll(async () => (await effective(A)).sources.record_classes).toBe('server');
      await expect(camera).toHaveText('People and cats');

      // Search finds the row by what it is about.
      await page.goto(`${fixture.origin}/settings/detection`);
      await page.locator('[data-settings-search]').fill('starts a recording');
      const hits = page.locator('[data-search-results] [data-search-hit]');
      await expect(hits).toHaveCount(1);
      await expect(hits).toContainText('Starts a recording');
      await expect(hits).toHaveAttribute('href', /records/);
      await policy('Starts a recording');
    } finally {
      await putOwn(A, {});
      await setRecordClasses(start.defaults.record_classes ?? null);
      await putAnalysis((value) => ({ ...value, defaults: { ...value.defaults, motion_records: start.defaults.motion_records } }));
    }
  });

  test('a press after the list changed elsewhere is a conflict, never a list computed from the new value', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await putOwn(A, { record_classes: null });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const button = control(page, 'records', 'events');
      await expect(button).toHaveText('Anything recognised');
      await button.click();
      const panel = page.locator('[data-settings-group="events"] [data-record-panel]');
      await expect(panel.locator('[data-record-class="302"]')).toHaveAttribute('aria-pressed', 'true');
      // Another admin sets Nothing recognised while the picker is open; the page hears it.
      await putOwn(A, { record_classes: [] });
      await expect(button).toHaveText('Nothing recognised');
      // Cats pressed, meant as "everything but cats" as the picker showed it.
      const sent = puts(page, `/cameras/${A}/analysis`);
      await panel.locator('[data-record-class="302"]').click();
      await expect(row(page, 'records', 'events').locator('[data-row-line]')).toContainText('Changed on another device');
      expect(sent).toHaveLength(0);
      expect((await own(A)).record_classes).toEqual([]);
      await policy('a press after a change elsewhere');
    } finally {
      await putOwn(A, {});
    }
  });

  test('plain motion turned on elsewhere, then Cats and Plain motion pressed while the first save is out: a conflict, and the picker says the presses stopped', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    await putOwn(A, { record_classes: null });
    // The page's PUTs wait until the test lets them go, so the second press is made while the first save is out.
    let release = () => {};
    const gate = new Promise<void>((resolve) => { release = resolve; });
    await page.route(`**/v0/cameras/${A}/analysis*`, async (route) => {
      if (route.request().method() === 'PUT') await gate;
      await route.continue();
    });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const button = control(page, 'records', 'events');
      await expect(button).toHaveText('Anything recognised');
      await button.click();
      const panel = page.locator('[data-settings-group="events"] [data-record-panel]');
      await expect(panel.locator('[data-record-class="motion"]')).toHaveAttribute('aria-pressed', 'false');
      // Another admin turns plain motion on for this camera; the page doesn't hear it yet.
      mirror.hold();
      await putOwn(A, { record_classes: null, motion_records: true });
      const sent = puts(page, `/cameras/${A}/analysis`);
      await panel.locator('[data-record-class="302"]').click();
      await expect.poll(() => sent.length).toBe(1);
      await panel.locator('[data-record-class="motion"]').click();
      release();
      // The Cats save meets the change to plain motion: the row's conflict, never a save that quietly keeps it, and
      // the Plain motion press behind it is not made; the picker says so and shows the server's values.
      await expect(row(page, 'records', 'events').locator('[data-row-line]')).toContainText('Changed on another device');
      await expect(panel.locator('[data-record-stopped]')).toBeVisible();
      await page.waitForTimeout(300);
      expect(sent.map((each) => each.status)).toEqual([412]);
      expect(await own(A)).toEqual({ record_classes: null, motion_records: true });
      await expect(panel.locator('[data-record-class="motion"]')).toHaveAttribute('aria-pressed', 'true');
      await expect(panel.locator('[data-record-class="302"]')).toHaveAttribute('aria-pressed', 'true');
      mirror.release();
      await policy('presses stopped');
    } finally {
      release();
      mirror.release();
      await page.unroute(`**/v0/cameras/${A}/analysis*`);
      await putOwn(A, {});
    }
  });

  test('a camera’s Use default on Starts a recording resets both keys, so an override of the other made elsewhere is reviewed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [/412/]);
    const mirror = await holdableMirror(page);
    await putOwn(A, { record_classes: [1] });
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${A}`);
      const records = row(page, 'records', 'events');
      await expect(records.locator('[data-source]')).toHaveAttribute('data-source', 'own');
      // Only the list is the camera's own as the page sees it; another admin gives it plain motion, unseen.
      mirror.hold();
      await putOwn(A, { record_classes: [1], motion_records: true });
      const sent = puts(page, `/cameras/${A}/analysis`);
      await records.locator('[data-use-default]').click();
      // Both keys in one change: the override made elsewhere is reviewed, never kept unseen.
      await expect(records.locator('[data-row-line]')).toContainText('Changed on another device');
      await page.waitForTimeout(300);
      expect(sent.map((each) => each.status)).toEqual([412]);
      expect(await own(A)).toEqual({ record_classes: [1], motion_records: true });
      mirror.release();

      // With nothing changed elsewhere, the reset is one PUT that leaves both keys out.
      await putOwn(A, { record_classes: [1] });
      await page.reload();
      await expect(records.locator('[data-source]')).toHaveAttribute('data-source', 'own');
      const reset = putTo(page, `/cameras/${A}/analysis`);
      await records.locator('[data-use-default]').click();
      expect((await reset).postDataJSON()).toEqual({});
      await expect.poll(() => own(A)).toEqual({});
      await policy('records reset');
    } finally {
      mirror.release();
      await putOwn(A, {});
    }
  });

  test('focus leaving the button and the panel together closes the picker, backward too, and Escape elsewhere then reaches its page', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/detection`);
    const button = control(page, 'records', 'defaults');
    const panel = page.locator('[data-settings-group="defaults"] [data-record-panel]');
    // Opened from the keyboard: the focus goes to the first chip; Shift+Tab goes back to the button, and it stays open.
    await button.focus();
    await page.keyboard.press('Enter');
    await expect(panel).toBeVisible();
    await expect(panel.locator('[data-record-class="any"]')).toBeFocused();
    // (WebKit leaves buttons out of the Tab order, so there the focus is put back on the button.)
    if (browserName === 'chromium') await page.keyboard.press('Shift+Tab');
    else await button.focus();
    await expect(button).toBeFocused();
    await expect(panel).toBeVisible();
    // Shift+Tab off the button leaves the picker: it closes, and the focus stays where it went.
    await page.keyboard.press('Shift+Tab');
    await expect(panel).toHaveCount(0);
    await expect(button).not.toBeFocused();
    await expect(button).toHaveAttribute('aria-expanded', 'false');
    // Escape pressed there is the page's, not the closed picker's.
    await page.evaluate(() => {
      (window as unknown as { escapes: boolean[] }).escapes = [];
      window.addEventListener('keydown', (event) => {
        if (event.key === 'Escape') (window as unknown as { escapes: boolean[] }).escapes.push(event.defaultPrevented);
      });
    });
    await page.keyboard.press('Escape');
    expect(await page.evaluate(() => (window as unknown as { escapes: boolean[] }).escapes)).toEqual([false]);
    await expect(button).not.toBeFocused();
    // Forward from the last chip leaves it too (in Chrome: WebKit's Tab has nothing after it that it stops on).
    if (browserName === 'chromium') {
      await button.focus();
      await page.keyboard.press('Enter');
      await panel.locator('[data-record-class="motion"]').focus();
      await page.keyboard.press('Tab');
      await expect(panel).toHaveCount(0);
    }
    await policy('picker focus');
  });

  test('a chip losing focus to nowhere closes the picker while the page has focus, and leaves it open when the window loses focus', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/settings/detection`);
    const button = control(page, 'records', 'defaults');
    const panel = page.locator('[data-settings-group="defaults"] [data-record-panel]');
    // Another window takes the focus: the chip blurs with nowhere to go, and the picker is still open on return.
    await button.focus();
    await page.keyboard.press('Enter');
    await expect(panel.locator('[data-record-class="any"]')).toBeFocused();
    await page.evaluate(() => {
      const hasFocus = document.hasFocus;
      document.hasFocus = () => false;
      (document.activeElement as HTMLElement | null)?.blur();
      setTimeout(() => { document.hasFocus = hasFocus; }, 200);
    });
    await page.waitForTimeout(300);
    await expect(panel).toBeVisible();
    // The focus leaves the chip for nowhere while the page keeps the focus: it closes, and Escape is the page's.
    await panel.locator('[data-record-class="any"]').focus();
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await expect(panel).toHaveCount(0);
    await expect(button).toHaveAttribute('aria-expanded', 'false');
    await page.evaluate(() => {
      (window as unknown as { escapes: boolean[] }).escapes = [];
      window.addEventListener('keydown', (event) => {
        if (event.key === 'Escape') (window as unknown as { escapes: boolean[] }).escapes.push(event.defaultPrevented);
      });
    });
    await page.keyboard.press('Escape');
    expect(await page.evaluate(() => (window as unknown as { escapes: boolean[] }).escapes)).toEqual([false]);
    await policy('picker blur');
  });

  test('on a phone the picker stays on screen, 8 px in from both edges', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page, { width: 390, height: 844 });
    const policy = await watch(page);
    const inside = async (group: string) => {
      const panel = page.locator(`[data-settings-group="${group}"] [data-record-panel]`);
      await expect(panel).toBeVisible();
      const box = await panel.boundingBox();
      expect(box).not.toBeNull();
      expect(box!.x, `${group}: left edge`).toBeGreaterThanOrEqual(8);
      expect(box!.x + box!.width, `${group}: right edge`).toBeLessThanOrEqual(390 - 8);
      await page.keyboard.press('Escape');
    };
    await page.goto(`${fixture.origin}/settings/detection`);
    await control(page, 'records', 'defaults').scrollIntoViewIfNeeded();
    await control(page, 'records', 'defaults').click();
    await inside('defaults');
    await page.goto(`${fixture.origin}/settings/cameras/${A}`);
    await control(page, 'records', 'events').scrollIntoViewIfNeeded();
    await control(page, 'records', 'events').click();
    await inside('events');
    await policy('picker on a phone');
  });

  test('screenshots: Starts a recording, with a grey still for every camera picture', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_RECORD_CLASSES_SHOTS || browserName !== 'chromium', 'Only with SW_RECORD_CLASSES_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    const still = greyStill();
    await useLoopbackApp(context, fixture.origin);
    await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(still)));
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const start = await analysis();
    await setRecordClasses([1, 2]);
    await putOwn(B, { record_classes: [302], motion_records: true });
    const shots = join(root, 'web/test-results/shots/ui-j22');
    await mkdir(shots, { recursive: true });
    try {
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/detection`);
      await expect(control(page, 'records', 'defaults')).toHaveText('People and vehicles');
      await row(page, 'records', 'defaults').scrollIntoViewIfNeeded();
      await page.waitForTimeout(300);
      await writeFile(join(shots, 'detection-row-desktop.png'), await page.screenshot());
      await control(page, 'records', 'defaults').click();
      await expect(page.locator('[data-record-panel]')).toBeVisible();
      await page.waitForTimeout(300);
      await writeFile(join(shots, 'detection-picker-desktop.png'), await page.screenshot());
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(control(page, 'records', 'events')).toHaveText('Cats and plain motion');
      await row(page, 'records', 'events').scrollIntoViewIfNeeded();
      await control(page, 'records', 'events').click();
      await expect(page.locator('[data-record-panel]')).toBeVisible();
      await page.waitForTimeout(500);
      await writeFile(join(shots, 'camera-picker-desktop.png'), await page.screenshot());
      await page.setViewportSize({ width: 390, height: 844 });
      await page.goto(`${fixture.origin}/settings/detection`);
      await row(page, 'records', 'defaults').scrollIntoViewIfNeeded();
      await control(page, 'records', 'defaults').click();
      await expect(page.locator('[data-record-panel]')).toBeVisible();
      await page.waitForTimeout(500);
      await writeFile(join(shots, 'detection-picker-phone.png'), await page.screenshot());
    } finally {
      await putOwn(B, {});
      await setRecordClasses(start.defaults.record_classes ?? null);
    }
  });

  test('screenshots, with a grey still for every camera picture', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_DETECTION_SHOTS || browserName !== 'chromium', 'Only with SW_DETECTION_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    const still = greyStill();
    await useLoopbackApp(context, fixture.origin);
    await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(still)));
    await context.addCookies([admin]);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    await putOwn(B, { schedule: 'always-10', preview_every_us: 30_000_000 });
    const shots = join(root, 'web/test-results/shots/ui-sw4');
    await mkdir(shots, { recursive: true });
    try {
      await page.setViewportSize({ width: 1440, height: 900 });
      await page.goto(`${fixture.origin}/settings/detection`);
      await expect(page.locator('[data-detector-now]')).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });
      await expect(page.locator(`[data-own-camera="${B}"] [data-camera-still]`)).toHaveAttribute('data-camera-still', 'picture', { timeout: 20_000 });
      await page.waitForTimeout(500);
      await writeFile(join(shots, 'detection-desktop.png'), await page.screenshot());
      // The page scrolls inside the Settings screen: its lower half (the cameras with their own values) in a second one.
      await page.locator('[data-settings-group="own-detection"]').scrollIntoViewIfNeeded();
      await page.evaluate(() => {
        for (const element of document.querySelectorAll('[data-settings-screen] *')) {
          if (element.scrollHeight > element.clientHeight + 1 && getComputedStyle(element).overflowY !== 'visible') element.scrollTop = element.scrollHeight;
        }
      });
      await page.waitForTimeout(200);
      await writeFile(join(shots, 'detection-desktop-lower.png'), await page.screenshot());
      // Use Defaults asks first, with each own value and the default it takes.
      await page.locator(`[data-use-defaults="${B}"]`).click();
      await expect(page.locator('[data-settings-dialog] [data-use-defaults-list] li')).toHaveCount(2);
      await page.waitForTimeout(300);
      await writeFile(join(shots, 'use-defaults-desktop.png'), await page.screenshot());
      await page.locator('[data-settings-dialog] [data-dialog-cancel]').click();
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await page.locator('[data-settings-group="events"]').scrollIntoViewIfNeeded();
      await page.waitForTimeout(500);
      await writeFile(join(shots, 'camera-events-desktop.png'), await page.screenshot());
      // A camera's Advanced detection with Other… proportions being typed.
      await page.goto(`${fixture.origin}/settings/cameras/${B}/detection`);
      await control(page, 'display_aspect').selectOption('other');
      await row(page, 'aspect').locator('[data-aspect-other]').fill('64:27');
      await row(page, 'aspect').scrollIntoViewIfNeeded();
      await page.waitForTimeout(500);
      await writeFile(join(shots, 'camera-advanced-desktop.png'), await page.screenshot());
      await page.setViewportSize({ width: 390, height: 844 });
      await page.goto(`${fixture.origin}/settings/detection`);
      await expect(page.locator('[data-detector-now]')).toHaveAttribute('data-detector-now', 'running', { timeout: 30_000 });
      await page.waitForTimeout(500);
      await writeFile(join(shots, 'detection-phone.png'), await page.screenshot());
    } finally {
      await putOwn(B, {});
    }
  });

  test('camera’s own events: four choices, saved on the camera, status line and web page link when stopped, and Copy to Other Cameras', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    const tap = await mirrorTap(page);
    const getCamera = async (id: string) => (await fixture.api<{ value: Record<string, unknown>; version: number }>('GET', `/cameras/${id}`)).value;
    try {
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      const ceRow = row(page, 'camera-events', 'events');
      await expect(ceRow).toBeVisible({ timeout: 15_000 });
      await expect(ceRow).toContainText('Camera’s own events');
      for (const [mode, label] of [
        ['off', 'Off'],
        ['observe', 'Watch only'],
        ['incidents', 'Make events'],
        ['hint', 'Help detection'],
      ] as const) {
        const option = ceRow.locator(`[data-camera-events-option="${mode}"]`);
        await expect(option).toContainText(label);
        await expect(option.locator('.help')).not.toBeEmpty();
      }
      await expect(ceRow.locator('[data-camera-events-radio="off"]')).toBeChecked();

      const savedPut = putTo(page, `/cameras/${B}`);
      await ceRow.locator('[data-camera-events-radio="incidents"]').check();
      const body = (await savedPut).postDataJSON() as { camera_events?: string };
      expect(body.camera_events).toBe('incidents');
      await expect.poll(async () => (await getCamera(B)).value.camera_events, { timeout: 10_000 }).toBe('incidents');

      // Stopped status shows the message verbatim and links to the camera's own web page.
      const prevHealth = tap.last('health', B);
      tap.upsert({
        ...prevHealth,
        resource: {
          ...prevHealth.resource,
          data: { ...prevHealth.resource.data, camera_events: { state: 'auth_failed', error: 'Camera events stopped: login refused' } },
        },
      });
      await expect(ceRow.locator('[data-camera-events-status="stopped"]')).toContainText('Camera events stopped: login refused');
      await expect(ceRow.locator('[data-camera-events-web-page]')).toHaveAttribute('href', /^https?:\/\//);

      // Receiving status hides the stopped web page link.
      tap.upsert({
        ...prevHealth,
        resource: {
          ...prevHealth.resource,
          data: { ...prevHealth.resource.data, camera_events: { state: 'ok' } },
        },
      });
      await expect(ceRow.locator('[data-camera-events-status="ok"]')).toHaveText('Receiving');
      await expect(ceRow.locator('[data-camera-events-web-page]')).toHaveCount(0);

      // Reload after mirrorTap advanced the cursor ahead of the server, before relying on server events again.
      await page.goto(`${fixture.origin}/settings/cameras/${B}`);
      await expect(ceRow.locator('[data-camera-events-radio="incidents"]')).toBeChecked({ timeout: 15_000 });

      // Change B to hint, then copy camera_events alone to A.
      const hintPut = putTo(page, `/cameras/${B}`);
      await ceRow.locator('[data-camera-events-radio="hint"]').check();
      await hintPut;
      await expect.poll(async () => (await getCamera(B)).value.camera_events, { timeout: 10_000 }).toBe('hint');

      await page.locator('[data-copy-open]').click();
      const dialog = page.locator('[data-settings-dialog="copy"]');
      await expect(dialog.locator('[data-copy-section="camera_events"]')).toBeVisible();
      await dialog.locator('[data-copy-section="recording"]').uncheck();
      await dialog.locator('[data-copy-section="retention"]').uncheck();
      await dialog.locator('[data-copy-section="camera_events"]').check();
      await dialog.locator(`[data-copy-target="${A}"] input[type="checkbox"]`).check();
      await dialog.locator('[data-copy-confirm]').click();
      await expect(dialog).toHaveCount(0);
      await expect.poll(async () => (await getCamera(A)).value.camera_events, { timeout: 10_000 }).toBe('hint');

      await policy('camera’s own events');
    } finally {
      for (const camId of [A, B]) {
        const current = await fixture.api<{ value: Record<string, unknown> }>('GET', `/cameras/${camId}`);
        if (current.value.value.camera_events !== 'off') {
          const { enabled: _enabled, ...rest } = current.value.value;
          await fixture.api('PUT', `/cameras/${camId}`, { ...rest, camera_events: 'off' }, { 'If-Match': current.etag ?? '' });
        }
      }
    }
  });
});

test.describe('settings detection with no detector installed', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    await redemption();
    fixture = await RecorderFixture.start(1, 'h264', false, false, false);
    await redemption();
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('the empty-model state: the command to run, the camera rows dimmed, no dot', async ({ context, page }) => {
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    const info = (await fixture.api<{ capabilities: string[] }>('GET', '/info')).value;
    expect(info.capabilities).not.toContain('analysis.v1');
    await page.goto(`${fixture.origin}/settings/detection`);
    await expect(page.locator('[data-detection-page]')).toHaveAttribute('data-no-model', '');
    await expect(row(page, 'model')).toContainText('No detector is installed. On the server’s computer, run “spywake models install”.');
    await expect(control(page, 'model')).toHaveCount(0);
    await expect(page.locator('[data-detector-now]')).toHaveAttribute('data-detector-now', 'none');
    await expect(page.locator('[data-detector-now]')).toHaveText('Not installed');
    await expect(row(page, 'schedule', 'defaults')).toHaveClass(/\bdim\b/);
    await expect(row(page, 'runs-on')).toHaveClass(/\bdim\b/);
    await expect(detectionLink(page).locator('[data-attention-dot]')).toHaveCount(0);
    // A camera's Events group is there, dimmed, with its sources.
    const id = fixture.cameras[0].id;
    await page.goto(`${fixture.origin}/settings/cameras/${id}`);
    await expect(row(page, 'schedule', 'events')).toHaveClass(/\bdim\b/);
    await expect(row(page, 'schedule', 'events').locator('[data-source]')).toHaveAttribute('data-source', 'default');
    await policy('no detector');
  });
});
