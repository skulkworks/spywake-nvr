import { randomUUID } from 'node:crypto';
import { expect, test } from '@playwright/test';
import type { BrowserContext, Page } from '@playwright/test';
import type { Info, Lane, MediaReply, Range } from '../../src/lib/sw/api';
import type {} from './driver';
import { buildDriver } from './driver-build';
import { RecorderFixture, useLoopbackApp, signIn } from './fixture';

let driver: string;
const sevenDays = 7 * 86_400_000_000;

function atPage(page: Page) {
  const events = () => page.evaluate(() => window.fixturePlayback.events());
  return {
    events,
    position: async (request: number | null | undefined) => (await events()).map(({ reply }) => reply)
      .find((reply): reply is Extract<MediaReply, { type: 'positioned' }> => reply?.type === 'positioned' && reply.request === request),
    shown: () => page.evaluate(() => window.fixturePlayback.status()),
    seek: (at: number) => page.evaluate((pts) => window.fixturePlayback.seek(pts), at),
    scrub: (at: number) => page.evaluate((pts) => window.fixturePlayback.scrub(pts), at),
    play: (rate: number) => page.evaluate((quarters) => window.fixturePlayback.play(quarters), rate),
    playback: (lane: number, action: Parameters<Window['fixturePlayback']['playback']>[1]) =>
      page.evaluate(([id, op]) => window.fixturePlayback.playback(id, op), [lane, action] as const),
  };
}

async function useDriver(context: BrowserContext, page: Page, recorder: RecorderFixture, cookies: Awaited<ReturnType<BrowserContext['cookies']>>) {
  await useLoopbackApp(context, recorder.origin);
  await context.addCookies(cookies);
  await page.goto(recorder.origin + '/#diagnostics');
  await page.evaluate(driver);
  await page.waitForFunction(() => !!window.fixturePlayback);
  return atPage(page);
}

async function coverage(recorder: RecorderFixture) {
  const now = (await recorder.api<Info>('GET', '/info')).value.now_us;
  return (await recorder.api<{ items: Range[] }>('GET',
    `/cameras/${recorder.cameras[0].id}/coverage?stream=sub&start_us=${now - 120_000_000}&end_us=${now}`)).value.items;
}

async function continuous(recorder: RecorderFixture, duration = 5_000_000) {
  let interval: Range | undefined;
  await expect.poll(async () => {
    interval = (await coverage(recorder)).find((item) => item.end_us - item.start_us >= duration);
    return !!interval;
  }, { timeout: 20_000 }).toBe(true);
  return interval!;
}

async function archive(page: Page, camera: string, range: Range, intervals: Range[]) {
  return page.evaluate(({ camera, range, intervals }) => window.fixturePlayback.archive(camera, range, intervals),
    { camera, range, intervals });
}

async function rawLane(page: Page, lane: Lane[]) {
  await page.evaluate((lanes) => window.fixturePlayback.openRaw(lanes), lane);
  await expect.poll(async () => (await atPage(page).events()).filter(({ reply }) => reply?.type === 'accepted').length).toBe(1);
}

function recordedLane(camera: string, range: Range, lane = 1): Lane {
  return { lane, camera_id: camera, stream: 'sub', tracks: false, codecs: ['avc'], source: { kind: 'recorded', range } };
}

test.describe('playback on the merged recorder', () => {
  let recorder: RecorderFixture;
  let cookies: Awaited<ReturnType<BrowserContext['cookies']>>;

  test.beforeAll(async ({ browser }) => {
    driver = await buildDriver();
    recorder = await RecorderFixture.start(1, 'h264');
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    try {
      await useLoopbackApp(context, recorder.origin);
      await signIn(await context.newPage(), recorder.origin, await recorder.invitation());
      cookies = await context.cookies();
    } finally { await context.close(); }
  });

  test.afterAll(async () => { await recorder?.close(); });

  test.afterEach(async ({ page }, info) => {
    if (info.status === info.expectedStatus) return;
    const trace = await page.evaluate(() => ({ events: window.fixturePlayback?.events(),
      presented: window.fixturePlayback?.presented(), status: window.fixturePlayback?.status() })).catch(() => null);
    await info.attach('playback trace', { contentType: 'application/json', body: JSON.stringify(trace, null, 2) });
  });

  test('crosses the advertised archive binding limit during play and seek', async ({ context, page }) => {
    const player = await useDriver(context, page, recorder, cookies);
    const interval = await continuous(recorder);
    const camera = recorder.cameras[0].id;
    await rawLane(page, [recordedLane(camera, interval)]);
    const preview = await player.playback(1, { op: 'scrub', at_us: interval.start_us + 2_000_000 });
    await expect.poll(async () => (await player.position(preview))?.precision).toBe('nearest_key');
    const boundary = (await player.position(preview))!.target_us;
    expect(boundary).toBeGreaterThan(interval.start_us + 1_000_000);
    const range = { start_us: boundary - sevenDays, end_us: interval.end_us };
    expect(await archive(page, camera, range, [interval])).toBe(sevenDays);

    await player.seek(boundary - 550_000);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThan(boundary - 650_000);
    await player.play(1);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0, { timeout: 12_000 }).toBeGreaterThan(boundary + 250_000);
    await page.evaluate(() => window.fixturePlayback.pause());
    const drawn = (await page.evaluate(() => window.fixturePlayback.presented())).filter(({ ptsUs }) =>
      ptsUs >= boundary - 700_000 && ptsUs < boundary + 280_000);
    const crossing = drawn.findIndex(({ ptsUs }) => ptsUs >= boundary);
    expect(crossing).toBeGreaterThan(0);
    expect(drawn[crossing].at - drawn[crossing - 1].at).toBeLessThan(600);
    for (let index = 1; index < drawn.length; index++) {
      expect(drawn[index].ptsUs - drawn[index - 1].ptsUs).toBeGreaterThan(0);
      expect(drawn[index].ptsUs - drawn[index - 1].ptsUs).toBeLessThan(110_000);
    }

    await player.seek(boundary - 350_000);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? Infinity).toBeLessThan(boundary);
    await player.seek(boundary + 400_000);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThan(boundary);
    const events = await player.events();
    const bindings = events.flatMap(({ command }) => command?.type === 'subscribe' ? command.lanes : []);
    const starts = bindings.map(({ source }) => source.kind === 'recorded' ? source.range.start_us : NaN);
    expect(starts.slice(-3)).toEqual([boundary, range.start_us, boundary]);
    expect(bindings.map(({ source }) => source)).toContainEqual({ kind: 'recorded', range: { start_us: range.start_us, end_us: boundary } });
    expect(bindings.every(({ source }) => source.kind === 'recorded' && source.range.end_us - source.range.start_us <= sevenDays)).toBe(true);
  });

  test('continues preroll across an in-GOP binding start after credit runs out', async ({ context, page }) => {
    const player = await useDriver(context, page, recorder, cookies);
    const interval = await continuous(recorder);
    const start = interval.start_us + 1_500_000;
    await rawLane(page, [recordedLane(recorder.cameras[0].id, { start_us: start, end_us: interval.end_us })]);
    const play = await player.playback(1, { op: 'play', at_us: start, rate_quarters: 1 });
    await expect.poll(async () => (await player.position(play))?.preroll_pictures ?? 0).toBeGreaterThan(17);
    const position = (await player.position(play))!;
    const firstCredit = await player.playback(1, { op: 'credit', for_request: play!, pictures: 17 });
    const pictures = async () => (await player.events()).flatMap(({ picture }) => picture ? [picture] : []);
    await expect.poll(async () => (await pictures()).length).toBe(17);
    expect((await pictures()).every(({ ptsUs }) => ptsUs < start)).toBe(true);

    const remaining = position.preroll_pictures - 17 + 3;
    const nextCredit = await player.playback(1, { op: 'credit', for_request: play!, pictures: remaining });
    await expect.poll(async () => (await pictures()).length).toBe(17 + remaining);
    const delivered = await pictures();
    const target = position.preroll_pictures;
    expect(delivered.slice(0, target).every(({ ptsUs }) => ptsUs < position.target_us)).toBe(true);
    expect(delivered[target].ptsUs).toBe(position.target_us);
    expect(delivered.slice(target + 1).every(({ ptsUs }) => ptsUs > position.target_us)).toBe(true);
    for (let i = 1; i < delivered.length; i++) expect(delivered[i].sequence).toBe(delivered[i - 1].sequence + 1);
    const events = await player.events();
    expect(events.flatMap(({ reply }) => reply?.type === 'accepted' ? [reply.request] : [])).toEqual(expect.arrayContaining([firstCredit, nextCredit]));
    expect(events.some(({ reply, disconnected }) => reply?.type === 'closed' || disconnected)).toBe(false);
  });

  test('preserves the displayed archive on temporary unavailable and retries the replacement', async ({ context, page }) => {
    const player = await useDriver(context, page, recorder, cookies);
    const interval = await continuous(recorder);
    const boundary = interval.start_us + 2_000_000;
    await archive(page, recorder.cameras[0].id, { start_us: boundary - sevenDays, end_us: interval.end_us }, [interval]);
    await player.seek(boundary - 500_000);
    await expect.poll(async () => (await player.shown()).phase).toBe('paused');
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThan(interval.start_us);
    const before = (await player.shown()).displayed;
    await recorder.stallFootage(true);
    try {
      await player.seek(boundary + 500_000);
      await expect.poll(async () => (await player.events()).some(({ reply }) =>
        reply?.type === 'rejected' && reply.error.code === 'unavailable'), { timeout: 15_000 }).toBe(true);
      expect((await player.shown()).displayed).toEqual(before);
    } finally { await recorder.stallFootage(false); }
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThan(boundary);
    const events = await player.events();
    const rejected = events.find(({ reply }) => reply?.type === 'rejected' && reply.error.code === 'unavailable')!;
    const retry = events.find(({ at, command }) => at > rejected.at && command?.type === 'subscribe');
    expect(retry!.at - rejected.at).toBeGreaterThan(100);
    expect(events.some(({ reply, disconnected }) => reply?.type === 'closed' || disconnected)).toBe(false);
  });

  test('rejects an oversized binding and retires only the stalled archive lane', async ({ context, page }) => {
    const player = await useDriver(context, page, recorder, cookies);
    const interval = await continuous(recorder);
    const lane = recordedLane(recorder.cameras[0].id, interval);
    const other = { ...lane, lane: 2 };
    await rawLane(page, [lane, other]);
    const target = interval.start_us + 500_000;
    const play = await player.playback(2, { op: 'play', at_us: target, rate_quarters: 4 });
    await expect.poll(async () => (await player.events()).some(({ reply }) => reply?.type === 'positioned' && reply.request === play)).toBe(true);
    const oversized: Lane = { ...lane, lane: 3, source: { kind: 'recorded',
      range: { start_us: interval.end_us - sevenDays - 1, end_us: interval.end_us } } };
    const refusal = await page.evaluate((lanes) => window.fixturePlayback.subscribe(lanes), [lane, other, oversized]);
    await expect.poll(async () => (await player.events()).some(({ reply }) =>
      reply?.type === 'rejected' && reply.request === refusal && reply.error.code === 'invalid_value')).toBe(true);

    await recorder.stallFootage(true);
    let queuedCredit: number | null | undefined;
    try {
      const replacement = await page.evaluate((lanes) => window.fixturePlayback.subscribe(lanes), [lane, other, { ...lane, lane: 3 }]);
      queuedCredit = await player.playback(2, { op: 'credit', for_request: play!, pictures: 2 });
      await expect.poll(async () => (await player.events()).some(({ reply }) =>
        reply?.type === 'rejected' && reply.request === replacement && reply.error.code === 'unavailable'), { timeout: 15_000 }).toBe(true);
    } finally { await recorder.stallFootage(false); }
    await expect.poll(async () => (await player.events()).some(({ reply }) => reply?.type === 'accepted' && reply.request === queuedCredit)).toBe(true);
    await expect.poll(async () => (await player.events()).filter(({ picture }) => picture?.lane === 2).length).toBe(2);

    await recorder.stallFootage(true);
    try {
      const seek = await player.playback(1, { op: 'seek', at_us: target });
      await expect.poll(async () => (await player.events()).some(({ reply }) =>
        reply?.type === 'rejected' && reply.request === seek && reply.error.code === 'unavailable'), { timeout: 15_000 }).toBe(true);
      await expect.poll(async () => (await player.events()).some(({ reply }) =>
        reply?.type === 'closed' && reply.lane === 1 && reply.reason === 'unavailable')).toBe(true);
    } finally { await recorder.stallFootage(false); }
    const credit = await player.playback(2, { op: 'credit', for_request: play!, pictures: 2 });
    await expect.poll(async () => (await player.events()).some(({ reply }) => reply?.type === 'accepted' && reply.request === credit)).toBe(true);
    await expect.poll(async () => (await player.events()).filter(({ picture }) => picture?.lane === 2).length).toBe(4);
    expect((await player.events()).some(({ reply, disconnected }) => reply?.type === 'closed' && reply.lane === 2 || disconnected)).toBe(false);
  });

  test('plays, seeks and scrubs through a real recording gap', async ({ context, page }) => {
    const player = await useDriver(context, page, recorder, cookies);
    await continuous(recorder);
    await recorder.updateCamera(0, { enabled: false });
    // Keep the ingest stopped long enough for the next run to leave a recorded hole.
    await page.waitForTimeout(2_200);
    await recorder.updateCamera(0, { enabled: true });
    let first: Range, next: Range;
    await expect.poll(async () => {
      const items = await coverage(recorder);
      const index = items.findIndex((item, i) => i > 0 && item.start_us - items[i - 1].end_us > 1_000_000 &&
        item.end_us - item.start_us > 1_500_000);
      if (index <= 0) return false;
      [first, next] = items.slice(index - 1, index + 1);
      return true;
    }, { timeout: 18_000 }).toBe(true);
    await archive(page, recorder.cameras[0].id, { start_us: first!.start_us, end_us: next!.end_us }, [first!, next!]);
    const middle = Math.round((first!.end_us + next!.start_us) / 2);
    await player.seek(first!.end_us - 500_000);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThan(first!.end_us - 600_000);
    await player.play(4);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThanOrEqual(next!.start_us);
    expect((await player.shown()).gaps.some((gap) => gap.start_us <= middle && gap.end_us > middle)).toBe(true);

    await player.seek(middle);
    await expect.poll(async () => (await player.shown()).target?.precision).toBe('gap_edge');
    await expect.poll(async () => (await player.shown()).phase).toBe('paused');
    expect((await player.shown()).gaps.some((gap) => gap.start_us <= middle && gap.end_us > middle)).toBe(true);
    await player.scrub(first!.end_us - 300_000);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? Infinity).toBeLessThan(first!.end_us);
    await player.scrub(next!.start_us + 300_000);
    await expect.poll(async () => (await player.shown()).displayed?.ptsUs ?? 0).toBeGreaterThanOrEqual(next!.start_us);
    const gap = await fetchGapInBrowser(page, recorder.cameras[0].id, first!.end_us - 400_000, next!.start_us + 400_000);
    expect(gap).toEqual({ status: 409, code: 'range_gap' });
  });
});

function fetchGapInBrowser(page: Page, camera: string, start: number, end: number) {
  return page.evaluate(async ({ camera, start, end }) => {
    const reply = await fetch(`/v0/cameras/${camera}/export?stream=sub&start_us=${start}&end_us=${end}`);
    return { status: reply.status, code: (await reply.json()).code };
  }, { camera, start, end });
}

test('reports and approves the discovered camera’s RTSP port before adding it', async ({ context, page }) => {
  const recorder = await RecorderFixture.start(0, 'h264', true);
  try {
    await recorder.api('PUT', '/credentials/' + randomUUID(),
      { name: 'Fixture camera', username: 'fixture', password: 'fixture-secret' }, { 'If-None-Match': '*' });
    await useLoopbackApp(context, recorder.origin);
    await signIn(page, recorder.origin, await recorder.invitation());
    await page.getByRole('link', { name: 'Add cameras' }).click();
    await page.getByRole('button', { name: 'Find ONVIF cameras' }).click();
    // The simulator's row: its address and model, and Add.
    const row = page.locator('[data-discovery-rows] > li');
    await expect(row).toHaveCount(1);
    await expect(row.locator('.address')).toHaveText('127.0.0.1');
    await expect(row.locator('.device')).toHaveText('Synthetic');
    await page.getByRole('button', { name: 'Add the camera at 127.0.0.1', exact: true }).click();
    const port = recorder.rtspApprovalPort;
    expect(port).not.toBe(554);
    await expect(page.getByText(`Approval is required for RTSP port ${port}.`, { exact: true })).toBeVisible();
    const cameras = () => recorder.api<{ items: { value: { endpoints: { main?: string } } }[] }>('GET', '/cameras');
    expect((await cameras()).value.items).toEqual([]);
    await page.getByRole('button', { name: `Approve port ${port} and add` }).click();
    // The row names the camera the server made, from the job read again after the add.
    await expect(row.locator('.action')).toHaveText('Added as Synthetic');
    const added = (await cameras()).value.items;
    expect(added).toHaveLength(1);
    expect(new URL(added[0].value.endpoints.main!).port).toBe(String(port));
    // A new scan finds the same device and the server says it is that camera already, so there is no Add.
    await page.getByRole('button', { name: 'Find ONVIF cameras' }).click();
    await expect(page.getByRole('button', { name: 'Looking for cameras…' })).toBeDisabled();
    await expect(page.getByText('This takes a few seconds.', { exact: true })).toBeVisible();
    await expect(row.locator('.action')).toHaveText('Added as Synthetic');
    await expect(row).toHaveAttribute('data-state', 'added');
    await expect(row.getByRole('button')).toHaveCount(0);
    expect((await cameras()).value.items).toHaveLength(1);
  } finally { await recorder.close(); }
});
