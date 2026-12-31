import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera, Item_for_Viewing, Page_for_Range, Viewing } from '../../src/lib/sw/api';
import { RecorderFixture, until, useLoopbackApp } from './fixture';

// ‹ and › and [ ] of the all-cameras timeline (package GRIDSTEPS): from event to event across its cameras. Against a
// loopback fixture server with the fake detector. Its script reaches every camera, so detection is on for one camera
// at a time while the events are made. No picture or screenshot is taken.

const S = 1_000_000;
type TestWindow = Window & { swDiagnostics?: boolean; swOverview?: () => { painted: boolean; playheadUs: number }; swGridSteps?: () => { cameras: string[]; plainMotion: boolean } };
const overview = (page: Page) => page.evaluate(() => (window as TestWindow).swOverview?.() ?? null);
const selection = (page: Page) => {
  const t = new URL(page.url()).searchParams.get('t');
  return t === null ? null : Number(t);
};
const button = (page: Page, name: string) => page.locator('[data-overview]').getByRole('button', { name, exact: true });
/** Whether a request is a step's own search. */
const isStep = (url: URL) => url.pathname === '/v0/incidents' && url.searchParams.get('limit') === '20';
const lit = (page: Page) => page.locator('a.tile[data-overview-lit]').evaluateAll((tiles) => tiles.map((tile) => tile.getAttribute('data-camera')));

async function open(context: BrowserContext, page: Page, fixture: RecorderFixture, cookie: Cookie, address: string) {
  await useLoopbackApp(context, fixture.origin);
  await context.addCookies([cookie]);
  await page.addInitScript(() => { (window as TestWindow).swDiagnostics = true; });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(fixture.origin + address);
  await expect.poll(async () => (await overview(page))?.painted, { timeout: 20_000 }).toBe(true);
}

test.describe('steps from event to event', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let a: string;
  let b: string;
  let first: IncidentItem;
  let motion: IncidentItem;
  let second: IncidentItem;
  let third: IncidentItem;

  async function detection(id: string, enabled: boolean) {
    const path = `/cameras/${id}/analysis`;
    const current = await fixture.api('GET', path);
    await fixture.api('PUT', path, { enabled }, { 'If-Match': current.etag ?? '' });
  }

  /** Something crossing one camera's picture for 3 s, as the finished event it became. */
  async function seen(id: string, kind: 'object' | 'motion', value: { class?: number; confidence: number }) {
    await detection(a, id === a);
    await detection(b, id === b);
    const from = (await fixture.api<Info>('GET', '/info')).value.now_us + 4 * S;
    await fixture.scriptAnalysis([{ from_us: from, to_us: from + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3], ...value }]);
    const item = await until(async () => {
      const page = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=${kind}&start_us=${from}&order=desc&limit=5`);
      return page.value.items.find((each) => each.end_us != null);
    }, 90_000, `No finished ${kind} event on the camera.`);
    await fixture.scriptAnalysis([]);
    return item;
  }

  async function plainMotion(value: Viewing['plain_motion']) {
    const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...current.value.value, plain_motion: value }, { 'If-Match': current.etag ?? '' });
  }

  test.beforeAll(async () => {
    test.setTimeout(480_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    [a, b] = fixture.cameras.map((camera) => camera.id);
    // Short pre-roll and post-roll, so an event ends a few seconds after its last sighting.
    for (const id of [a, b]) {
      const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
      const { settings } = current.value.value;
      const main = [...settings.main.filter((each) => each.key !== 'pre_roll_us' && each.key !== 'post_roll_us'),
        { key: 'pre_roll_us', value: 2 * S }, { key: 'post_roll_us', value: 3 * S }];
      await fixture.api('PUT', `/cameras/${id}`, { ...current.value.value, settings: { main, sub: settings.sub } }, { 'If-Match': current.etag ?? '' });
    }
    first = await seen(a, 'object', { class: 1, confidence: 0.9 });
    motion = await seen(a, 'motion', { confidence: 0.05 });
    second = await seen(b, 'object', { class: 2, confidence: 0.9 });
    third = await seen(a, 'object', { class: 1, confidence: 0.9 });
    const objects = (await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=asc&limit=50')).value.items;
    expect(objects.map((item) => [item.camera_id, item.start_us])).toEqual([[a, first.start_us], [b, second.start_us], [a, third.start_us]]);
    expect(motion.start_us).toBeGreaterThan(first.start_us);
    expect(motion.start_us).toBeLessThan(second.start_us);
  });

  test.afterAll(async () => { await fixture?.close(); });

  test('the buttons and [ ] go from event to event across the cameras, from live to the oldest and back to live', async ({ context, page }) => {
    const asked: URLSearchParams[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (isStep(url)) asked.push(url.searchParams);
    });
    await open(context, page, fixture, admin, '/?ov=1');
    const previous = button(page, 'Previous event');
    const next = button(page, 'Next event');
    await expect(previous).toBeEnabled();
    await expect(previous).toHaveAttribute('title', 'Previous event ([)');
    // Live: nothing to step on to.
    await expect(next).toHaveCount(0);
    await page.keyboard.press(']');
    await previous.click();
    await expect.poll(() => selection(page)).toBe(third.start_us);
    // The one search is ‹'s: ] while live asked nothing.
    expect(asked.map((query) => query.get('order'))).toEqual(['desc']);
    await expect.poll(() => lit(page)).toEqual([a]);
    await expect(next).toHaveAttribute('title', 'Next event (])');
    await page.keyboard.press('[');
    await expect.poll(() => selection(page)).toBe(second.start_us);
    await expect.poll(() => lit(page)).toEqual([b]);
    await expect(previous).toBeEnabled();
    // Past the plain motion, to the oldest: nothing is older.
    await previous.click();
    await expect.poll(() => selection(page)).toBe(first.start_us);
    await expect(previous).toBeDisabled();
    // [ with nothing older asks nothing: the only search after it is ]'s, and it starts from here.
    const before = asked.length;
    await page.keyboard.press('[');
    await page.keyboard.press(']');
    await expect.poll(() => selection(page)).toBe(second.start_us);
    expect(asked.slice(before).map((query) => [query.get('order'), Number(query.get('start_us'))])).toEqual([['asc', first.start_us]]);
    await expect(previous).toBeEnabled();
    await next.click();
    await expect.poll(() => selection(page)).toBe(third.start_us);
    expect(new URL(page.url()).searchParams.get('ov')).toBe('1');
    await page.keyboard.press(']');
    await expect.poll(() => selection(page)).toBeNull();
    await expect(page.locator('[data-grid-state="live"]')).toBeVisible();
    expect(await lit(page)).toEqual([]);

    expect(asked.length).toBeGreaterThan(0);
    for (const query of asked) {
      expect(query.get('cameras')!.split(',').sort()).toEqual([a, b].sort());
      expect(query.get('kinds')).toBe('object');
    }
  });

  test('a grid that is playing goes on playing from the event', async ({ context, page }) => {
    await open(context, page, fixture, admin, `/?ov=1&t=${second.start_us}`);
    await button(page, 'Play').click();
    await expect(button(page, 'Pause')).toBeVisible();
    await button(page, 'Next event').click();
    await expect.poll(() => selection(page)).toBe(third.start_us);
    await expect(button(page, 'Pause')).toBeVisible();
    await expect.poll(async () => (await overview(page))!.playheadUs).toBeGreaterThan(third.start_us + S);
    // The tiles' players begin again at an earlier event too.
    await button(page, 'Pause').click();
    await open(context, page, fixture, admin, `/?ov=1&t=${third.start_us}`);
    await button(page, 'Play').click();
    await page.keyboard.press('[');
    await expect.poll(() => selection(page)).toBe(second.start_us);
    await expect(button(page, 'Pause')).toBeVisible();
    const picture = page.locator(`a.tile[data-camera="${b}"] [data-grid-player][data-recorded-picture]`);
    await expect(picture).toHaveCount(1, { timeout: 10_000 });
    expect(Number(await picture.getAttribute('data-recorded-picture'))).toBeLessThan(second.start_us + 12 * S);
  });

  test('plain motion is a step only while Viewing lists it', async ({ context, page }) => {
    try {
      await plainMotion('listed');
      await open(context, page, fixture, admin, `/?ov=1&t=${first.start_us}`);
      const steps = () => page.evaluate(() => (window as TestWindow).swGridSteps?.() ?? null);
      // Viewing and the cameras have arrived: what a step looks at now.
      await expect.poll(async () => { const now = await steps(); return now && [now.plainMotion, now.cameras.length]; }).toEqual([true, 2]);
      await page.keyboard.press(']');
      await expect.poll(() => selection(page)).toBe(motion.start_us);
    } finally {
      await plainMotion('faint');
    }
  });

  test('an event that no longer counts is no longer marked', async ({ context, page }) => {
    try {
      await plainMotion('listed');
      await open(context, page, fixture, admin, `/?ov=1&t=${first.start_us}`);
      const listed = () => page.evaluate(() => (window as TestWindow).swGridSteps?.().plainMotion ?? null);
      await expect.poll(listed).toBe(true);
      await page.keyboard.press(']');
      await expect.poll(() => selection(page)).toBe(motion.start_us);
      await expect.poll(() => lit(page)).toEqual([a]);
      await plainMotion('faint');
      await expect.poll(listed).toBe(false);
      await expect.poll(() => lit(page), { timeout: 5_000 }).toEqual([]);
      expect(selection(page)).toBe(motion.start_us);
    } finally {
      await plainMotion('faint');
    }
  });

  test('[ while the playhead is dragged asks nothing, and the drag ends where it is let go', async ({ context, page }) => {
    let asked = 0;
    page.on('request', (request) => { if (isStep(new URL(request.url()))) asked++; });
    await open(context, page, fixture, admin, '/?ov=1');
    const canvas = (await page.locator('[data-overview-canvas]').boundingBox())!;
    const y = canvas.y + canvas.height - 8;
    await page.mouse.move(canvas.x + canvas.width * 0.7, y);
    await page.mouse.down();
    await page.mouse.move(canvas.x + canvas.width * 0.5, y, { steps: 5 });
    await expect.poll(async () => (await overview(page))!.playheadUs).toBeLessThan(first.start_us - 3600 * S);
    await page.keyboard.press('[');
    // Long enough for a step to be answered by a server on this machine.
    await page.waitForTimeout(500);
    expect(selection(page)).toBeNull();
    await page.mouse.up();
    await expect.poll(() => selection(page)).not.toBeNull();
    expect(selection(page)!).toBeLessThan(first.start_us - 3600 * S);
    expect(asked).toBe(0);
  });

  test('closing the timeline lets go of a step still being answered', async ({ context, page }) => {
    let answer = () => {};
    const held = new Promise<void>((resolve) => { answer = resolve; });
    await page.route(isStep, async (route) => {
      await held;
      await route.fallback().catch(() => {});
    });
    const ended = new Promise<string>((resolve) => {
      page.on('requestfailed', (request) => { if (isStep(new URL(request.url()))) resolve('dropped'); });
      page.on('requestfinished', (request) => { if (isStep(new URL(request.url()))) resolve('answered'); });
    });
    await open(context, page, fixture, admin, '/?ov=1');
    const asked = page.waitForRequest((request) => isStep(new URL(request.url())));
    await button(page, 'Previous event').click();
    await asked;
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-overview]')).toHaveCount(0);
    answer();
    expect(await ended).toBe('dropped');
    // Still live, also once the timeline is open again.
    await page.keyboard.press('t');
    await expect(button(page, 'Previous event')).toBeVisible();
    expect(selection(page)).toBeNull();
  });

  test('the event’s tile stays marked through a pause, and no longer once the grid has gone live or elsewhere', async ({ context, page }) => {
    await open(context, page, fixture, admin, '/?ov=1');
    await button(page, 'Previous event').click();
    await expect.poll(() => lit(page)).toEqual([a]);
    await button(page, 'Play').click();
    await expect.poll(async () => (await overview(page))!.playheadUs).toBeGreaterThan(third.start_us);
    await button(page, 'Pause').click();
    await expect.poll(() => selection(page)).toBeGreaterThan(third.start_us);
    expect(await lit(page)).toEqual([a]);
    await button(page, 'Go live').click();
    await expect.poll(() => lit(page)).toEqual([]);
    // Back within the event by the address, as Back does: the person's own move marks nothing.
    const within = third.start_us + S / 2;
    await page.evaluate((address) => {
      history.pushState(null, '', address);
      dispatchEvent(new PopStateEvent('popstate'));
    }, `/?ov=1&t=${within}`);
    await expect.poll(async () => (await overview(page))!.playheadUs).toBe(within);
    await expect(button(page, 'Play')).toBeVisible();
    expect(await lit(page)).toEqual([]);
  });

  test('a camera this person may not play back is never asked about or stepped to', async ({ context, page }) => {
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Steps viewer', grants: [
      { camera_id: a, live: true, playback: true }, { camera_id: b, live: true, playback: false },
    ] });
    const named: string[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (isStep(url)) named.push(url.searchParams.get('cameras') ?? 'every camera');
    });
    await open(context, page, fixture, await fixture.sessionCookie(viewer), '/?ov=1');
    await button(page, 'Previous event').click();
    await expect.poll(() => selection(page)).toBe(third.start_us);
    await page.keyboard.press('[');
    await expect.poll(() => selection(page)).toBe(first.start_us);
    expect(new Set(named)).toEqual(new Set([a]));
  });
});

test.describe('steps on a server without events', () => {
  let fixture: RecorderFixture;
  let starts: number[];

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264');
    const runs = async () => {
      const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
      const read = await Promise.all((['main', 'sub'] as const).map(async (stream) =>
        (await fixture.api<Page_for_Range>('GET', `/cameras/${fixture.cameras[0].id}/coverage?stream=${stream}&start_us=${now - 600 * S}&end_us=${now}`)).value.items));
      return read.every((items) => items.length > 0) ? read : null;
    };
    await until(async () => (await runs()) ?? undefined, 60_000, 'Nothing was recorded.');
    await new Promise((resolve) => setTimeout(resolve, 5_000));
    await fixture.setRecordingMode(0, 'off');
    await new Promise((resolve) => setTimeout(resolve, 8_000));
    await fixture.setRecordingMode(0, 'continuous');
    starts = await until(async () => {
      const read = await runs();
      if (!read?.every((items) => items.length === 2)) return undefined;
      return [0, 1].map((run) => Math.min(...read.map((items) => items[run].start_us)));
    }, 60_000, 'Recording did not start again after the gap.');
  });

  test.afterAll(async () => { await fixture?.close(); });

  test('without events the buttons and [ ] go between recordings', async ({ context, page }) => {
    await open(context, page, fixture, await fixture.sessionCookie(), `/?ov=1&t=${starts[0]}`);
    await expect(button(page, 'Previous event')).toHaveCount(0);
    await expect(button(page, 'Previous recording')).toBeDisabled();
    await button(page, 'Next recording').click();
    await expect.poll(() => selection(page)).toBe(starts[1]);
    await expect(button(page, 'Next recording')).toBeDisabled();
    await page.keyboard.press('[');
    await expect.poll(() => selection(page)).toBe(starts[0]);
    // While live there is nothing between recordings to go back to, as before.
    await button(page, 'Go live').click();
    await expect(button(page, 'Previous recording')).toHaveCount(0);
  });
});
