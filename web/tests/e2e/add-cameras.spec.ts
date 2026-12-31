import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { AddCandidates, Candidate, Item_for_Discovery } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';
import { routeSampleStills } from './sample-stills';

// Settings → Cameras → Add Cameras…, in Chrome and WebKit, against the fixture server built with its test hooks.
// Every context goes through useLoopbackApp before its first page, so nothing outside 127.0.0.1 is contacted. The
// discovery answers here are the page's own routes with made-up devices at documentation addresses (192.0.2.x): no scan
// runs. recorder.spec.ts covers a real scan of the loopback camera simulator. The screenshots (only with
// SW_ADD_CAMERAS_SHOTS=1) answer every picture request with an illustrated sample
// scene, so no camera's picture is in them.

/** Page errors and console errors, none expected unless `allowed` (such as the browser's own line for a 429). */
function watch(page: Page, allowed: readonly RegExp[] = []) {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    if (message.type() === 'error' && !allowed.some((pattern) => pattern.test(message.text()))) errors.push(`console: ${message.text()}`);
  });
  return (where: string) => expect(errors, where).toEqual([]);
}

const candidate = (n: number, more: Partial<Candidate> = {}): Candidate => ({
  id: `00000000-0000-4000-8000-0000000001${String(n).padStart(2, '0')}`,
  address: `192.0.2.${n}`,
  methods: ['onvif'],
  endpoints: { main: `rtsp://192.0.2.${n}/`, sub: null },
  management: { url: `http://192.0.2.${n}/onvif/device_service`, driver: 'onvif' },
  warnings: [],
  ...more,
});

/** A discovery job answered by the page's routes: its start says running, and its reads too until `finish`, then `end`. */
async function routedDiscovery(page: Page, candidates: () => Candidate[], end: 'complete' | 'failed' = 'complete') {
  const id = randomUUID();
  let finished = false;
  let starts = 0;
  let reads = 0;
  const job = (state: 'running' | 'complete' | 'failed'): Item_for_Discovery => ({
    id, version: 1, value: { state, expires_us: 9_000_000_000_000_000, candidates: state === 'complete' ? candidates() : [] },
  });
  await page.route('**/v0/discoveries', (route) => {
    starts++;
    return route.fulfill({ status: 202, contentType: 'application/json', body: JSON.stringify(job('running')) });
  });
  await page.route(`**/v0/discoveries/${id}`, (route) => {
    reads++;
    return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(job(finished ? end : 'running')) });
  });
  return {
    id,
    finish() { finished = true; },
    starts: () => starts,
    reads: () => reads,
  };
}

test.describe('add cameras', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let cameraId: string;
  let cameraName: string;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    ({ id: cameraId, name: cameraName } = fixture.cameras[0]);
    // The Cameras list behind the sheet shows a still: wait until the server reads them (503 just after it starts).
    await fixture.picturesReadable();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function openSheet(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, setUp = true) {
    if (setUp) {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
    }
    await page.setViewportSize(size);
    await page.goto(`${fixture.origin}/settings/cameras`);
    await page.locator('[data-add-cameras]').click();
    return page.locator('[data-settings-dialog] [data-discovery]');
  }

  test('the search says it is working, then each found camera is a row in address order with its make and model, and one already added says what it is', async ({ context, page }) => {
    const errors = watch(page);
    const found = [
      candidate(100, { make: 'Lorex', model: 'LNB9242B' }),
      candidate(10, { make: 'Lorex', model: 'LNB9242B', camera_id: cameraId, camera_name: cameraName, camera_match: 'key' }),
      candidate(9, { model: 'LNB9232S' }),
      candidate(21),
    ];
    const job = await routedDiscovery(page, () => found);
    const sheet = await openSheet(context, page);
    const find = sheet.locator('[data-discovery-find]');
    await expect(find).toHaveText('Find ONVIF cameras');
    await find.click();
    // Searching: the button is disabled, turns a spinner and says what it is doing, and the sheet says it takes a while.
    await expect(find).toBeDisabled();
    await expect(find).toHaveText('Looking for cameras…');
    await expect(find.locator('.spinner')).toBeVisible();
    await expect(sheet.locator('[data-discovery-searching]')).toHaveText('This takes a few seconds.');
    await expect.poll(job.reads).toBeGreaterThan(1);
    await expect(find).toBeDisabled();
    job.finish();
    await expect(find).toHaveText('Find ONVIF cameras');
    await expect(find).toBeEnabled();
    await expect(sheet.locator('[data-discovery-searching]')).toHaveCount(0);

    // The rows, by address as numbers: .9 before .10 before .21 before .100.
    const rows = sheet.locator('[data-discovery-rows] > li');
    await expect(rows).toHaveCount(4);
    expect(await rows.evaluateAll((items) => items.map((item) => item.getAttribute('data-address')))).toEqual(
      ['192.0.2.9', '192.0.2.10', '192.0.2.21', '192.0.2.100']);
    await expect(sheet.locator('[data-discovery-summary]')).toHaveText('4 cameras found · 1 added');
    await expect(rows.nth(0).locator('.address')).toHaveText('192.0.2.9');
    await expect(rows.nth(0).locator('.device')).toHaveText('LNB9232S');
    await expect(rows.nth(2).locator('.device')).toHaveText('Make and model not given');
    await expect(rows.nth(3).locator('.device')).toHaveText('Lorex LNB9242B');
    for (const n of [0, 2, 3]) await expect(rows.nth(n).getByRole('button', { name: `Add the camera at ${await rows.nth(n).getAttribute('data-address')}` })).toBeVisible();

    // Already added: its name, linking to its page, and no Add.
    const added = rows.nth(1);
    await expect(added).toHaveAttribute('data-state', 'added');
    await expect(added.locator('.action')).toHaveText(`Added as ${cameraName}`);
    await expect(added.getByRole('link', { name: cameraName })).toHaveAttribute('href', `/settings/cameras/${cameraId}`);
    await expect(added.getByRole('button')).toHaveCount(0);
    expect(job.starts()).toBe(1);
    errors('rows');
  });

  test('an add turns its row into “Added as” the name the add answered, with no read of the job after it, and an error stays on its row', async ({ context, page }) => {
    const errors = watch(page);
    const made = randomUUID();
    const found = () => [candidate(14, { model: 'LNB9242B' }), candidate(15, { model: 'LNB9242B' })];
    const job = await routedDiscovery(page, found);
    const sent: AddCandidates[] = [];
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    // Once the first add has answered, the job has expired: any read of it now answers 410.
    let expired = false;
    let lateReads = 0;
    await page.route(`**/v0/discoveries/${job.id}`, (route) => {
      if (!expired) return route.fallback();
      lateReads++;
      return route.fulfill({ status: 410, contentType: 'application/json', body: JSON.stringify({ code: 'expired', message: 'Expired.' }) });
    });
    await page.route(`**/v0/discoveries/${job.id}/add`, async (route) => {
      const body = route.request().postDataJSON() as AddCandidates;
      sent.push(body);
      const [id] = body.candidates;
      if (id === candidate(14).id) {
        await held;
        expired = true;
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ candidate_id: id, camera_id: made, camera_name: 'Porch' }]) });
      }
      return route.fulfill({ status: 200, contentType: 'application/json',
        body: JSON.stringify([{ candidate_id: id, error: { code: 'forbidden', message: 'The camera refused every saved login.' } }]) });
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const rows = sheet.locator('[data-discovery-rows] > li');
    await expect(rows).toHaveCount(2);
    await rows.nth(0).getByRole('button', { name: 'Add the camera at 192.0.2.14' }).click();
    // While it adds, the row says so, and nothing else can be added or searched.
    await expect(rows.nth(0).locator('.action')).toHaveText('Adding…');
    await expect(rows.nth(1).getByRole('button', { name: 'Add the camera at 192.0.2.15' })).toBeDisabled();
    await expect(sheet.locator('[data-discovery-find]')).toBeDisabled();
    const readsBefore = job.reads();
    release();
    await expect(rows.nth(0).locator('.action')).toHaveText('Added as Porch');
    await expect(rows.nth(0).getByRole('link', { name: 'Porch' })).toHaveAttribute('href', `/settings/cameras/${made}`);
    await expect(rows.nth(0).getByRole('button')).toHaveCount(0);
    // The next Add is there as soon as the add has answered.
    await expect(rows.nth(1).getByRole('button', { name: 'Add the camera at 192.0.2.15' })).toBeEnabled();
    await expect(sheet.locator('[data-discovery-summary]')).toHaveText('2 cameras found · 1 added');
    await page.waitForTimeout(500);
    expect(job.reads() + lateReads, 'no read of the job after the add').toBe(readsBefore);
    expect(job.starts(), 'no other scan').toBe(1);

    await rows.nth(1).getByRole('button', { name: 'Add the camera at 192.0.2.15' }).click();
    await expect(rows.nth(1).getByRole('alert')).toHaveText('The camera refused every saved login.');
    await expect(rows.nth(1).getByRole('button', { name: 'Add the camera at 192.0.2.15' })).toBeEnabled();
    await expect(rows.nth(0).locator('.action')).toHaveText('Added as Porch');
    expect(sent.map(({ candidates }) => candidates)).toEqual([[candidate(14).id], [candidate(15).id]]);
    errors('after the adds');
  });

  test('an address match says “Added as” with Add anyway, two devices at one address both do, and a key match has no button', async ({ context, page }) => {
    const errors = watch(page);
    const shed = randomUUID();
    const made = randomUUID();
    let addedAnyway = false;
    const found = () => [
      candidate(10, { model: 'LNB9242B', camera_id: cameraId, camera_name: cameraName, camera_match: 'key' }),
      candidate(18, { model: 'LNB9232S', ...(addedAnyway
        ? { camera_id: made, camera_name: 'Lorex LNB9232S', camera_match: 'key' }
        : { camera_id: shed, camera_name: 'Shed', camera_match: 'address' }) }),
      candidate(18, { id: '00000000-0000-4000-8000-0000000002ff', model: 'LNB9242B', camera_id: shed, camera_name: 'Shed', camera_match: 'address' }),
    ];
    const job = await routedDiscovery(page, found);
    const sent: AddCandidates[] = [];
    await page.route(`**/v0/discoveries/${job.id}/add`, (route) => {
      const body = route.request().postDataJSON() as AddCandidates;
      sent.push(body);
      addedAnyway = true;
      return route.fulfill({ status: 200, contentType: 'application/json',
        body: JSON.stringify([{ candidate_id: body.candidates[0], camera_id: made, camera_name: 'Lorex LNB9232S' }]) });
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const rows = sheet.locator('[data-discovery-rows] > li');
    await expect(rows).toHaveCount(3);
    // The key match: the same device for certain, so nothing to press.
    await expect(rows.nth(0).locator('.action')).toHaveText(`Added as ${cameraName}`);
    await expect(rows.nth(0).getByRole('button')).toHaveCount(0);
    // Both devices answering from 192.0.2.18 are likely Shed, and each may still be added as a new camera.
    for (const n of [1, 2]) {
      await expect(rows.nth(n).locator('.added')).toHaveText('Added as Shed');
      await expect(rows.nth(n).getByRole('button', { name: 'Add the device at 192.0.2.18 as a new camera' })).toHaveText('Add anyway');
    }
    const anyway = rows.filter({ hasText: 'LNB9232S' });
    await anyway.getByRole('button', { name: 'Add the device at 192.0.2.18 as a new camera' }).click();
    await expect(anyway.locator('.added')).toHaveText('Added as Lorex LNB9232S');
    await expect(anyway.getByRole('button')).toHaveCount(0);
    await expect(rows.filter({ hasText: 'LNB9242B' }).locator('[data-add-anyway]')).toBeEnabled();
    expect(sent.map(({ candidates }) => candidates)).toEqual([[candidate(18).id]]);
    errors('add anyway');
  });

  test('an add anyway that needs a port approved keeps “Added as Shed”, counted, with the approval beside it', async ({ context, page }) => {
    const errors = watch(page);
    const shed = randomUUID();
    const made = randomUUID();
    const job = await routedDiscovery(page, () => [candidate(18, { model: 'LNB9232S', camera_id: shed, camera_name: 'Shed', camera_match: 'address' })]);
    const sent: AddCandidates[] = [];
    await page.route(`**/v0/discoveries/${job.id}/add`, (route) => {
      const body = route.request().postDataJSON() as AddCandidates;
      sent.push(body);
      const answer = body.rtsp_ports?.length
        ? { candidate_id: body.candidates[0], camera_id: made, camera_name: 'Lorex LNB9232S' }
        : { candidate_id: body.candidates[0], error: { code: 'unsupported_feature', message: 'The camera streams on an RTSP port nobody approved.' }, rtsp_port: 8554 };
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([answer]) });
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const row = sheet.locator('[data-discovery-rows] > li');
    await row.getByRole('button', { name: 'Add the device at 192.0.2.18 as a new camera' }).click();
    // Once the add has answered: still Shed, still counted, with the port's approval offered beside it.
    await expect(row.locator('.note')).toHaveText('Approval is required for RTSP port 8554.');
    await expect(row.locator('.added')).toHaveText('Added as Shed');
    await expect(sheet.locator('[data-discovery-summary]')).toHaveText('1 camera found · all added');
    const approve = row.getByRole('button', { name: 'Approve port 8554 and add the device at 192.0.2.18 as a new camera' });
    await expect(approve).toHaveText('Approve port 8554 and add anyway');
    await approve.click();
    await expect(row.locator('.added')).toHaveText('Added as Lorex LNB9232S');
    await expect(row.getByRole('button')).toHaveCount(0);
    expect(sent.map(({ rtsp_ports }) => rtsp_ports ?? [])).toEqual([[], [{ candidate_id: candidate(18).id, port: 8554 }]]);
    errors('port approval beside an address match');
  });

  const throttled = (seconds: number) => ({ status: 429, contentType: 'application/json', headers: { 'retry-after': String(seconds) },
    body: JSON.stringify({ code: 'rate_limited', message: 'Too many requests.' }) });

  test('a throttled start shows the wait, with the button unavailable until it is over', async ({ context, page }) => {
    const errors = watch(page, [/status of 429/]);
    const job = await routedDiscovery(page, () => [candidate(30, { model: 'LNB9242B' })]);
    let refused = 0;
    await page.route('**/v0/discoveries', (route) => {
      if (refused++ === 0) return route.fulfill(throttled(3));
      return route.fallback();
    });
    const sheet = await openSheet(context, page);
    const find = sheet.locator('[data-discovery-find]');
    job.finish();
    await find.click();
    const wait = sheet.locator('[data-discovery-wait]');
    await expect(wait).toHaveText(/^The server is busy\. Try again in [23] s\.$/);
    await expect(find).toBeDisabled();
    await expect(find).toHaveText('Find ONVIF cameras');
    await expect(sheet.getByRole('alert')).toHaveCount(0);
    // Once the wait is over the button is back, and a search goes ahead.
    await expect(find).toBeEnabled({ timeout: 6_000 });
    await expect(wait).toHaveCount(0);
    await find.click();
    await expect(sheet.locator('[data-discovery-rows] > li')).toHaveCount(1);
    expect(job.starts()).toBe(1);
    errors('throttled start');
  });

  test('a throttled poll keeps the job and reads it again after Retry-After, without ending the search', async ({ context, page }) => {
    const errors = watch(page, [/status of 429/]);
    const job = await routedDiscovery(page, () => [candidate(31, { model: 'LNB9242B' })]);
    const reads: { at: number; status: number }[] = [];
    await page.route(`**/v0/discoveries/${job.id}`, (route) => {
      const first = reads.length === 0;
      reads.push({ at: Date.now(), status: first ? 429 : 200 });
      if (first) return route.fulfill(throttled(2));
      job.finish();
      return route.fallback();
    });
    const sheet = await openSheet(context, page);
    const find = sheet.locator('[data-discovery-find]');
    await find.click();
    await expect.poll(() => reads.length).toBe(1);
    // Still searching, with no error, while it waits.
    await page.waitForTimeout(1_000);
    expect(reads.length, 'no read before Retry-After').toBe(1);
    await expect(find).toHaveText('Looking for cameras…');
    await expect(sheet.getByRole('alert')).toHaveCount(0);
    await expect(sheet.locator('[data-discovery-rows] > li')).toHaveCount(1, { timeout: 6_000 });
    expect(reads[1].at - reads[0].at, 'the next read waited for Retry-After').toBeGreaterThanOrEqual(1_900);
    expect(job.starts(), 'the same job, no new scan').toBe(1);
    errors('throttled poll');
  });

  test('a start’s wait outlives closing the sheet, and reopening it shows the same countdown', async ({ context, page }) => {
    const errors = watch(page, [/status of 429/]);
    let starts = 0;
    await page.route('**/v0/discoveries', (route) => { starts++; return route.fulfill(throttled(30)); });
    const sheet = await openSheet(context, page);
    await sheet.locator('[data-discovery-find]').click();
    const wait = sheet.locator('[data-discovery-wait]');
    await expect(wait).toHaveText(/^The server is busy\. Try again in (30|29|28) s\.$/);
    const dialog = page.locator('[data-settings-dialog]');
    await dialog.getByRole('button', { name: 'Done' }).click();
    await expect(dialog).toHaveCount(0);
    await page.locator('[data-add-cameras]').click();
    // The same wait, counting down from where it was, and Find still unavailable.
    await expect(wait).toHaveText(/^The server is busy\. Try again in (30|29|28|27) s\.$/);
    await expect(sheet.locator('[data-discovery-find]')).toBeDisabled();
    await page.waitForTimeout(500);
    expect(starts, 'reopening sent no start').toBe(1);
    errors('wait across reopening');
  });

  test('a throttled start without a usable Retry-After waits 10 seconds, with the same countdown', async ({ context, page }) => {
    const errors = watch(page, [/status of 429/]);
    let starts = 0;
    await page.route('**/v0/discoveries', (route) => {
      starts++;
      return route.fulfill({ status: 429, contentType: 'application/json', body: JSON.stringify({ code: 'rate_limited', message: 'Too many requests.' }) });
    });
    const sheet = await openSheet(context, page);
    const find = sheet.locator('[data-discovery-find]');
    await find.click();
    await expect(sheet.locator('[data-discovery-wait]')).toHaveText(/^The server is busy\. Try again in (10|9|8) s\.$/);
    await expect(find).toBeDisabled();
    await expect(sheet.getByRole('alert')).toHaveCount(0);
    expect(starts).toBe(1);
    errors('wait without a header');
  });

  test('a failed scan and an empty one say so in words, with the button back', async ({ context, page }) => {
    const errors = watch(page);
    const failing = await routedDiscovery(page, () => [], 'failed');
    const sheet = await openSheet(context, page);
    const find = sheet.locator('[data-discovery-find]');
    failing.finish();
    await find.click();
    await expect(sheet.getByRole('alert')).toHaveText('The search for cameras failed. Try again.');
    await expect(find).toBeEnabled();
    await expect(find).toHaveText('Find ONVIF cameras');
    await page.unrouteAll();
    const empty = await routedDiscovery(page, () => []);
    empty.finish();
    await find.click();
    await expect(sheet.locator('[data-discovery-empty]')).toContainText('No cameras found.');
    await expect(sheet.getByRole('alert')).toHaveCount(0);
    await expect(sheet.locator('[data-discovery-rows]')).toHaveCount(0);
    await expect(find).toBeEnabled();
    errors('failed and empty');
  });

  test('“Added as” opens that camera’s page and closes the sheet', async ({ context, page }) => {
    const errors = watch(page);
    const job = await routedDiscovery(page, () => [candidate(10, { model: 'LNB9242B', camera_id: cameraId, camera_name: cameraName })]);
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    await sheet.getByRole('link', { name: cameraName }).click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${cameraId}`);
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    errors('opened');
  });

  test('a refused save shows the server’s sentence, an answer that is only a code is put in one, and Basic-only says why in words', async ({ context, page }) => {
    const errors = watch(page);
    const saved = 'The server couldn’t save this camera: the main stream address has a query parameter the server doesn’t take.';
    const answers: Record<string, object> = {
      [candidate(40).id]: { code: 'invalid_value', message: saved, reason: 'stream_query', field: 'endpoints.main' },
      [candidate(41).id]: { code: 'invalid_value', message: 'invalid value' },
      [candidate(42).id]: { code: 'unsupported_feature', message: 'This camera only accepts a password sent in a form anyone on the network can read, so the server didn’t send it.', reason: 'basic_only' },
    };
    const job = await routedDiscovery(page, () => [candidate(40, { model: 'LNB9232S' }), candidate(41, { model: 'LNB9232S' }), candidate(42, { model: 'OBSBOT Meet 2' })]);
    await page.route(`**/v0/discoveries/${job.id}/add`, (route) => {
      const [id] = (route.request().postDataJSON() as AddCandidates).candidates;
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ candidate_id: id, error: answers[id] }]) });
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const rows = sheet.locator('[data-discovery-rows] > li');
    await expect(rows).toHaveCount(3);
    for (const n of [40, 41, 42]) {
      await rows.getByRole('button', { name: `Add the camera at 192.0.2.${n}` }).click();
      await expect(sheet.locator(`[data-address="192.0.2.${n}"]`).getByRole('alert')).toBeVisible();
    }
    await expect(sheet.locator('[data-address="192.0.2.40"]').getByRole('alert')).toHaveText(saved);
    await expect(sheet.locator('[data-address="192.0.2.41"]').getByRole('alert')).toHaveText('The server couldn’t add this camera (invalid value).');
    await expect(sheet.locator('[data-address="192.0.2.42"]').getByRole('alert')).toHaveText(
      'This camera only accepts a password sent in a form anyone on the network can read, so the server didn’t send it.');
    // None of them offers a login: a login is not what is wrong.
    await expect(sheet.locator('[data-enter-login]')).toHaveCount(0);
    errors('refusals');
  });

  test('with no saved login that fits, the row asks for one and sends it with the add: a failed request clears the old answer, a refusal says so, a port approval asks for the password again, and the password goes nowhere else', async ({ context, page }) => {
    const errors = watch(page, [/503/]);
    const password = 'synthetic-Kq7%row-secret';
    const found = [candidate(43, { model: 'LNB9232S' })];
    const job = await routedDiscovery(page, () => found);
    const sent: AddCandidates[] = [];
    const made = randomUUID();
    let busyOnce = true;
    await page.route(`**/v0/discoveries/${job.id}/add`, (route) => {
      const body = route.request().postDataJSON() as AddCandidates;
      sent.push(body);
      const [id] = body.candidates;
      if (body.login && busyOnce) {
        busyOnce = false;
        return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'The server is busy. Try again.' }) });
      }
      const answer = !body.login
        ? { candidate_id: id, error: { code: 'invalid_value', message: 'None of the server’s saved logins could be tried at this camera.', reason: 'no_credential' } }
        : body.login.password !== password
          ? { candidate_id: id, error: { code: 'forbidden', message: 'The camera refused this login.', reason: 'credential_refused' } }
          : !body.rtsp_ports?.length
            ? { candidate_id: id, rtsp_port: 8554, error: { code: 'unsupported_feature', message: 'The camera streams on RTSP port 8554, which needs approval.' } }
            : { candidate_id: id, camera_id: made, camera_name: 'LNB9232S' };
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([answer]) });
    });
    // No login is written to the server's credentials by the page: the server saves it once the camera accepts it.
    const writes: string[] = [];
    page.on('request', (request) => {
      if (new URL(request.url()).pathname.startsWith('/v0/credentials') && request.method() !== 'GET') writes.push(request.method());
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const row = sheet.locator('[data-address="192.0.2.43"]');
    await row.getByRole('button', { name: 'Add the camera at 192.0.2.43' }).click();
    await expect(row.getByRole('alert')).toHaveText('None of the server’s saved logins could be tried at this camera. Enter its login to add it.');
    // No Add again with the same logins: the row offers to enter one, with the Connection sheet's fields.
    await expect(row.getByRole('button', { name: 'Add the camera at 192.0.2.43' })).toHaveCount(0);
    await row.getByRole('button', { name: 'Enter the login for the camera at 192.0.2.43' }).click();
    const form = row.locator('[data-login-form]');
    const user = form.getByLabel('User name');
    const secret = form.getByLabel('Password');
    const submit = form.locator('[data-login-add]');
    await expect(user).toBeFocused();
    await expect(secret).toHaveAttribute('type', 'password');
    await submit.click();
    await expect(form.locator('[data-login-line]')).toHaveText('Enter the camera’s user name.');
    expect(sent).toHaveLength(1);

    // A request that fails: the old answer is gone, the sheet says why, and the password is cleared.
    await user.fill('admin');
    await secret.fill('not-it');
    await submit.click();
    await expect(sheet.locator('.message')).toHaveText('The request to add this camera failed. The server is busy. Try again.');
    await expect(row.getByRole('alert')).toHaveCount(0);
    await expect(secret).toHaveValue('');
    await expect(user).toHaveValue('admin');

    // A login the camera refuses: the row says so, and the form stays for another try, its password cleared.
    await secret.fill('not-it');
    await submit.click();
    await expect(row.locator('.identity [role="alert"]')).toHaveText('The camera refused this login. Check the user name and password, then try again.');
    await expect(secret).toHaveValue('');
    await expect(secret).toBeFocused();
    expect(sent[2]).toEqual({ candidates: [found[0].id], login: { username: 'admin', password: 'not-it' } });

    // The right one, on a camera that streams on a port to approve: the approval is the form's, with the password again.
    await secret.fill(password);
    await secret.press('Enter');
    await expect(row.locator('.identity [role="status"]')).toHaveText('Approval is required for RTSP port 8554.');
    await expect(secret).toHaveValue('');
    await expect(form.locator('[data-login-line]')).toHaveText('Enter the password again to approve port 8554 and add the camera with this login.');
    await expect(submit).toHaveText('Approve port 8554 and add');
    await expect(row.locator('.action button')).toHaveCount(0);
    await secret.fill(password);
    await submit.click();
    await expect(row.locator('.action')).toHaveText('Added as LNB9232S');
    await expect(form).toHaveCount(0);
    expect(sent[4]).toEqual({
      candidates: [found[0].id], login: { username: 'admin', password }, rtsp_ports: [{ candidate_id: found[0].id, port: 8554 }],
    });
    expect(writes).toEqual([]);
    // The password is in no field, line or other part of the page once the add has answered.
    expect(await page.content()).not.toContain(password);
    errors('login entry');
  });

  test('a port to approve after a login entry keeps its need for the login: cancelling leaves the approval, which reopens the form, and a failed approval request keeps the port', async ({ context, page }) => {
    const errors = watch(page, [/503/]);
    const password = 'synthetic-Jt4^approval';
    const found = [candidate(45, { model: 'LNB9232S' })];
    const job = await routedDiscovery(page, () => found);
    const sent: AddCandidates[] = [];
    let busyOnce = true;
    await page.route(`**/v0/discoveries/${job.id}/add`, (route) => {
      const body = route.request().postDataJSON() as AddCandidates;
      sent.push(body);
      const [id] = body.candidates;
      if (body.login && body.rtsp_ports?.length && busyOnce) {
        busyOnce = false;
        return route.fulfill({ status: 503, contentType: 'application/json', body: JSON.stringify({ code: 'unavailable', message: 'The server is busy. Try again.' }) });
      }
      const answer = !body.login
        ? { candidate_id: id, error: { code: 'invalid_value', message: 'None of the server’s saved logins could be tried at this camera.', reason: 'no_credential' } }
        : !body.rtsp_ports?.length
          ? { candidate_id: id, rtsp_port: 8554, error: { code: 'unsupported_feature', message: 'The camera streams on RTSP port 8554, which needs approval.' } }
          : { candidate_id: id, camera_id: randomUUID(), camera_name: 'LNB9232S' };
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([answer]) });
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const row = sheet.locator('[data-address="192.0.2.45"]');
    const note = row.locator('.identity [role="status"]');
    await row.getByRole('button', { name: 'Add the camera at 192.0.2.45' }).click();
    await row.getByRole('button', { name: 'Enter the login for the camera at 192.0.2.45' }).click();
    const form = row.locator('[data-login-form]');
    await form.getByLabel('User name').fill('admin');
    await form.getByLabel('Password').fill(password);
    await form.locator('[data-login-add]').click();
    await expect(note).toHaveText('Approval is required for RTSP port 8554.');
    await expect(form.locator('[data-login-add]')).toHaveText('Approve port 8554 and add');

    // Cancelled: the approval is still offered, and pressing it reopens the form instead of adding without the login.
    await form.locator('[data-login-cancel]').click();
    await expect(form).toHaveCount(0);
    await expect(note).toHaveText('Approval is required for RTSP port 8554.');
    await row.getByRole('button', { name: 'Approve port 8554 and add the camera at 192.0.2.45 with its login' }).click();
    await expect(form.getByLabel('User name')).toHaveValue('admin');
    await expect(form.getByLabel('Password')).toHaveValue('');
    await expect(form.getByLabel('Password')).toBeFocused();
    await expect(form.locator('[data-login-add]')).toHaveText('Approve port 8554 and add');
    expect(sent).toHaveLength(2);

    // The approval request fails: the sheet says so, and the port and its need for the login stay.
    await form.getByLabel('Password').fill(password);
    await form.locator('[data-login-add]').click();
    await expect(sheet.locator('.message')).toHaveText('The request to add this camera failed. The server is busy. Try again.');
    await expect(note).toHaveText('Approval is required for RTSP port 8554.');
    await expect(form.locator('[data-login-add]')).toHaveText('Approve port 8554 and add');
    await expect(form.getByLabel('Password')).toHaveValue('');
    await form.locator('[data-login-cancel]').click();
    await expect(row.getByRole('button', { name: 'Approve port 8554 and add the camera at 192.0.2.45 with its login' })).toBeVisible();
    await row.getByRole('button', { name: 'Approve port 8554 and add the camera at 192.0.2.45 with its login' }).click();
    await form.getByLabel('Password').fill(password);
    await form.locator('[data-login-add]').click();
    await expect(row.locator('.action')).toHaveText('Added as LNB9232S');
    // Every add after the login entry carried it, and every one after the port's answer carried the approval.
    const approval = { candidates: [found[0].id], login: { username: 'admin', password }, rtsp_ports: [{ candidate_id: found[0].id, port: 8554 }] };
    expect(sent.slice(1)).toEqual([{ candidates: [found[0].id], login: { username: 'admin', password } }, approval, approval]);
    expect(await page.content()).not.toContain(password);
    errors('approval with a login');
  });

  test('closing the sheet while a login’s add runs leaves nothing behind, and the sheet opens again without it', async ({ context, page }) => {
    const errors = watch(page);
    const password = 'synthetic-Wd2!closing';
    const found = [candidate(44, { model: 'LNB9232S' })];
    const job = await routedDiscovery(page, () => found);
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => { release = resolve; });
    const sent: AddCandidates[] = [];
    const adds = () => sent.length;
    await page.route(`**/v0/discoveries/${job.id}/add`, async (route) => {
      const body = route.request().postDataJSON() as AddCandidates;
      sent.push(body);
      const [id] = body.candidates;
      if (!body.login) {
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ candidate_id: id, error: { code: 'invalid_value', message: 'None of the server’s saved logins could be tried at this camera.', reason: 'no_credential' } }]) });
      }
      await held;
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ candidate_id: id, camera_id: randomUUID(), camera_name: 'LNB9232S' }]) });
    });
    const sheet = await openSheet(context, page);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    const row = sheet.locator('[data-address="192.0.2.44"]');
    await row.getByRole('button', { name: 'Add the camera at 192.0.2.44' }).click();
    await row.getByRole('button', { name: 'Enter the login for the camera at 192.0.2.44' }).click();
    const form = row.locator('[data-login-form]');
    await form.getByLabel('User name').fill('admin');
    await form.getByLabel('Password').fill(password);
    await form.locator('[data-login-add]').click();
    await expect(row.locator('.working')).toHaveText('Adding…');
    await expect.poll(adds).toBe(2);
    // The add carries the login itself: nothing was written to the server's logins first, so nothing is left there.
    expect(sent[1]).toEqual({ candidates: [found[0].id], login: { username: 'admin', password } });
    // The sheet is closed, by a click outside it, while the add is still running; the answer arrives after it has gone.
    await page.mouse.click(5, 5);
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
    release();
    await page.waitForTimeout(300);
    expect(await page.content()).not.toContain(password);
    await page.locator('[data-add-cameras]').click();
    const again = page.locator('[data-settings-dialog] [data-discovery]');
    await expect(again.locator('[data-login-form]')).toHaveCount(0);
    expect(await page.content()).not.toContain(password);
    errors('closed during the add');
  });

  test('screenshots: a refused save’s sentence, and a row asking for a login', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_ADD_LOGIN_SHOTS || browserName !== 'chromium', 'Only with SW_ADD_LOGIN_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await routeSampleStills(context, { [cameraId]: 'porch' }, 'porch');
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const found = [
      candidate(11, { model: 'LNB9242B', camera_id: randomUUID(), camera_name: 'Driveway', camera_match: 'address' }),
      candidate(12, { model: 'LNB9232S' }),
      candidate(13, { model: 'LNB9232S' }),
    ];
    const job = await routedDiscovery(page, () => found);
    await page.route(`**/v0/discoveries/${job.id}/add`, (route) => {
      const [id] = (route.request().postDataJSON() as AddCandidates).candidates;
      const error = id === candidate(12).id
        ? { code: 'invalid_value', reason: 'stream_query', field: 'endpoints.main',
          message: 'The server couldn’t save this camera: the main stream address has a query parameter the server doesn’t take: only channel, subtype, stream and profile (numbers), unicast (true or false) and proto (letters and digits).' }
        : { code: 'invalid_value', reason: 'no_credential', message: 'None of the server’s saved logins could be tried at this camera.' };
      return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify([{ candidate_id: id, error }]) });
    });
    const shots = join(root, 'web/test-results/shots/add2');
    await mkdir(shots, { recursive: true });
    const sheet = await openSheet(context, page, { width: 1440, height: 900 }, false);
    job.finish();
    await sheet.locator('[data-discovery-find]').click();
    await sheet.getByRole('button', { name: 'Add the camera at 192.0.2.12' }).click();
    await expect(sheet.locator('[data-address="192.0.2.12"]').getByRole('alert')).toBeVisible();
    await sheet.getByRole('button', { name: 'Add the camera at 192.0.2.13' }).click();
    await expect(sheet.locator('[data-address="192.0.2.13"]').getByRole('alert')).toBeVisible();
    await page.waitForTimeout(300);
    await writeFile(join(shots, 'refusal-desktop.png'), await page.screenshot());
    await sheet.getByRole('button', { name: 'Enter the login for the camera at 192.0.2.13' }).click();
    const form = sheet.locator('[data-login-form]');
    await form.getByLabel('User name').fill('admin');
    await form.getByLabel('Password').fill('synthetic');
    await page.waitForTimeout(300);
    await writeFile(join(shots, 'login-desktop.png'), await page.screenshot());
    await page.setViewportSize({ width: 390, height: 844 });
    await form.scrollIntoViewIfNeeded();
    await page.waitForTimeout(300);
    await writeFile(join(shots, 'login-phone.png'), await page.screenshot());
  });

  test('screenshots: searching, and the results with cameras already added, at desktop and phone widths', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_ADD_CAMERAS_SHOTS || browserName !== 'chromium', 'Only with SW_ADD_CAMERAS_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await routeSampleStills(context, { [cameraId]: 'porch' }, 'porch');
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const names = ['Driveway', 'Front door', 'Garage', 'Back yard', 'Side gate', 'Porch', 'Patio', 'Shed', 'Carport'];
    // Ten devices as the owner's server found them: eight of one model and two of another, the model alone as an
    // ONVIF scan gives it, and nine already cameras, configured by RTSP address from a file, so matched by address.
    const found = Array.from({ length: 10 }, (_, i) => {
      const n = [11, 12, 13, 14, 15, 16, 17, 18, 19, 20][i];
      const model = i === 3 || i === 7 ? 'LNB9232S' : 'LNB9242B';
      const known = i === 7 ? {} : { camera_id: randomUUID(), camera_name: names[i > 7 ? i - 1 : i], camera_match: 'address' as const };
      return candidate(n, { model, ...known });
    });
    const shots = join(root, 'web/test-results/shots/add1');
    await mkdir(shots, { recursive: true });
    for (const [name, size] of [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]] as const) {
      await page.unroute('**/v0/discoveries');
      const job = await routedDiscovery(page, () => found);
      const sheet = await openSheet(context, page, size, false);
      await sheet.locator('[data-discovery-find]').click();
      await expect(sheet.locator('[data-discovery-searching]')).toBeVisible();
      await page.waitForTimeout(300);
      await writeFile(join(shots, `searching-${name}.png`), await page.screenshot());
      job.finish();
      await expect(sheet.locator('[data-discovery-rows] > li')).toHaveCount(10);
      await page.waitForTimeout(300);
      await writeFile(join(shots, `results-${name}.png`), await page.screenshot());
      await page.locator('[data-settings-dialog]').getByRole('button', { name: 'Done' }).click();
    }
  });
});
