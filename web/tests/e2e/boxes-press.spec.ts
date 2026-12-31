import { randomUUID } from 'node:crypto';
import { expect, test, type Browser, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera, Item_for_Viewing } from '../../src/lib/sw/api';
import type { BoxProbe } from '../../src/lib/sw/box-paint';
import { RecorderFixture, useLoopbackApp, type ScriptedBox } from './fixture';

// Presses on boxes, boxes in a snapshot, and the events player's own tracks, in Chrome and WebKit, against
// the fixture server with its test analysis and scripted boxes. Every context goes through useLoopbackApp before its
// first page, and every browser is the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted.
//
// Pictures: nothing here saves, opens, attaches or keeps a picture of a camera, a screenshot or a canvas export. Boxes
// are read through the media worker's probe (places, opacity, and whether their ink is there). The snapshot test reads
// the snapshot the page makes, inside the page, and takes back only a count of pixels in the person colour near the
// scripted box; the browser is never asked to save it.
//
// The scene: a large box A walks a little and then stands still, which closes its event (a track that stops moving
// leaves its event once the server calls it stationary). A small box B then moves slowly inside A and makes a second
// event. So two boxes from two events overlap on the picture, A faint (still) and B in full.

const S = 1_000_000;
const PERSON = [255, 116, 0];
type Rect = [number, number, number, number];

type TestWindow = Window & {
  swCameraProbe?: (lane: 'live' | 'recorded') => Promise<BoxProbe | null>;
  swCameraZoom?: () => { box: { left: number; top: number; width: number; height: number } | null };
  __swBlobs?: Blob[];
};

const A_STILL: Rect = [0.15, 0.2, 0.4, 0.6];

async function listObjectIncidents(fixture: RecorderFixture, cameraId: string): Promise<IncidentItem[]> {
  return (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${cameraId}&kinds=object&order=desc&limit=50`)).value.items;
}

test.describe('presses on boxes, snapshot boxes and the events player', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let id: string;
  let first: IncidentItem;
  let second: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(420_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    cookie = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    // Short pre and post roll, so A's event closes soon after A stands still.
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
    const settings = [
      ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
      { key: 'pre_roll_us', value: 2 * S },
      { key: 'post_roll_us', value: 3 * S },
    ];
    await fixture.api('PUT', `/cameras/${id}`, {
      ...current.value.value,
      settings: { main: settings, sub: current.value.value.settings.sub },
    }, { 'If-Match': current.etag ?? '' });

    // The detector looks at ten pictures a second (its default is one), so B's box is measured often and stays drawn
    // between measurements however busy the machine is.
    const analysis = `/cameras/${id}/analysis`;
    const overrides = await fixture.api<unknown>('GET', analysis);
    await fixture.api('PUT', analysis, { schedule: 'always-10' }, { 'If-Match': overrides.etag ?? '' });

    const t0 = (await fixture.api<Info>('GET', '/info')).value.now_us + 3 * S;
    // A walks far enough to count as moving (an edge shifts by more than half its box's shorter side), then stands.
    const a: ScriptedBox[] = [
      { from_us: t0, to_us: t0 + 4 * S - 1, from: [0.55, 0.2, 0.4, 0.6], to: A_STILL },
      { from_us: t0 + 4 * S, to_us: t0 + 900 * S, from: A_STILL, to: A_STILL },
    ];
    await fixture.scriptAnalysis(a);
    await expect.poll(async () => {
      first = (await listObjectIncidents(fixture, id)).find((item) => item.end_us != null)!;
      return first !== undefined;
    }, { timeout: 150_000, message: 'A stood still and its event closed' }).toBe(true);

    // B starts more than a minute after A's activity ended, so the lists give the two events a row each (the list groups
    // events less than a minute apart into one row, and the player features its whole row's tracks).
    const t1 = Math.max((await fixture.api<Info>('GET', '/info')).value.now_us + S, first.activity_end_us + 66 * S);
    // B comes in quickly (so it counts as moving), then sways between 0.22 and 0.30 across, 4 s each way: fast enough
    // for the server to see motion and look at every picture it is given (a box that barely moves is looked for only
    // every few seconds, and its box is not drawn in between), never still long enough to be stationary. Its sides stay
    // well inside A's, so it is no part of A, and it is reported a little more confident than A: the tracker drops the
    // less confident of two boxes of one kind when it lies (almost) wholly inside the other.
    const b = (x: number): Rect => [x, 0.35, 0.08, 0.25];
    const sway: ScriptedBox[] = [{ from_us: t1, to_us: t1 + 3 * S - 1, from: b(0.34), to: b(0.22), confidence: 0.95 }];
    for (let leg = 0, at = t1 + 3 * S; leg < 150; leg++, at += 4 * S) {
      sway.push({ from_us: at, to_us: at + 4 * S - 1, from: b(leg % 2 ? 0.3 : 0.22), to: b(leg % 2 ? 0.22 : 0.3), confidence: 0.95 });
    }
    await fixture.scriptAnalysis([...a, ...sway]);
    await expect.poll(async () => {
      second = (await listObjectIncidents(fixture, id)).find((item) => item.id !== first.id)!;
      return second !== undefined && second.track_ids.length > 0;
    }, { timeout: 150_000, message: 'B made a second event' }).toBe(true).catch(async (error: unknown) => {
      console.log('incidents', JSON.stringify(await listObjectIncidents(fixture, id)));
      const mirror = (await fixture.api<{ items: { resource: { kind: string; data: unknown } }[] }>('GET', '/snapshot?limit=200')).value;
      console.log('tracks', JSON.stringify(mirror.items.filter(({ resource }) => resource.kind === 'track').map(({ resource }) => resource.data)));
      throw error;
    });
    expect(second.track_ids.some((track) => first.track_ids.includes(track)), 'A is not in the second event').toBe(false);
    expect(second.activity_start_us - first.activity_end_us).toBeGreaterThan(60 * S);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(browser: Browser, touch = false, as: Cookie = cookie) {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, hasTouch: touch, acceptDownloads: false });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([as]);
    const page = await context.newPage();
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    return { context, page, errors };
  }

  const screen = (page: Page) => page.locator('[data-camera-screen]').first();

  /** Both boxes as the worker drew them on `lane`, with their ink found: A the large one, B the small one. */
  async function scene(page: Page, lane: 'live' | 'recorded' = 'live', timeout = 30_000) {
    let last: BoxProbe | null = null;
    const pick = (probe: BoxProbe | null) => {
      if (!probe || !probe.reference || probe.boxes.length < 2) return null;
      const byWidth = [...probe.boxes].sort((x, y) => y.picture[2] - x.picture[2]);
      const [a, b] = byWidth;
      if (Math.abs(a.picture[2] - 0.4) > 0.02 || Math.abs(b.picture[2] - 0.08) > 0.02) return null;
      if (!a.ink.every(Boolean) || !b.ink.every(Boolean)) return null;
      return { probe, a, b };
    };
    for (const until = Date.now() + timeout; Date.now() < until && !pick(last); await page.waitForTimeout(150)) {
      last = await page.evaluate((which) => (window as TestWindow).swCameraProbe?.(which) ?? null, lane);
    }
    const found = pick(last);
    expect(found, `both boxes drawn on ${lane}: last probe ${JSON.stringify(last)}`).not.toBeNull();
    return found!;
  }

  /** The page point at fractions `fx`, `fy` of the picture, and the picture's size in CSS px. */
  async function pictureAt(page: Page, fx: number, fy: number) {
    const box = (await page.evaluate(() => (window as TestWindow).swCameraZoom?.().box ?? null))!;
    expect(box).not.toBeNull();
    return { x: box.left + fx * box.width, y: box.top + fy * box.height, width: box.width, height: box.height };
  }

  /** Waits until the picture's place has settled: the same over half a second. */
  async function settledPicture(page: Page) {
    const place = () => page.evaluate(() => JSON.stringify((window as TestWindow).swCameraZoom?.().box ?? null));
    let before = '';
    await expect.poll(async () => {
      const now = await place();
      const same = now !== 'null' && now === before;
      before = now;
      return same;
    }, { intervals: [500] }).toBe(true);
  }

  async function fresh(page: Page) {
    await page.goto(`${fixture.origin}/camera/${id}`);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await settledPicture(page);
    // Read last, just before a press: B moves about 0.02 of the picture's width a second.
    return scene(page);
  }

  const selected = (page: Page) => screen(page).getAttribute('data-selected-event');

  test('a click on a box opens its event at once and leaves the timeline as it is; the smallest box and a label win; elsewhere it does nothing', async ({ browser }) => {
    test.setTimeout(150_000);
    const { context, page, errors } = await open(browser);

    // On B, inside A: B's event.
    const { b } = await fresh(page);
    let at = await pictureAt(page, b.picture[0] + b.picture[2] / 2, b.picture[1] + b.picture[3] / 2);
    await page.mouse.click(at.x, at.y);
    await expect(screen(page)).toHaveAttribute('data-selected-event', second.id);
    await expect.poll(() => new URL(page.url()).searchParams.get('ev')).toBe(second.id);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');

    // On A outside B: A's event, though A is still now and its event closed.
    await fresh(page);
    at = await pictureAt(page, 0.48, 0.72);
    await page.mouse.click(at.x, at.y);
    await expect(screen(page)).toHaveAttribute('data-selected-event', first.id);

    // On B's label tab, which lies over A: B's event.
    const labelled = await fresh(page);
    expect(labelled.b.label).not.toBeNull();
    const [lx, ly, lw, lh] = labelled.b.label!.canvas;
    const canvas = (await screen(page).locator('canvas.shown').boundingBox())!, { ratio } = labelled.probe;
    await page.mouse.click(canvas.x + (lx + lw / 2) / ratio, canvas.y + (ly + lh / 2) / ratio);
    await expect(screen(page)).toHaveAttribute('data-selected-event', second.id);

    // Outside every box, and 8 px left of A (past the mouse's 6 px): nothing happens, with the timeline down or up. The
    // timeline coming up moves the picture, so each point is found again.
    await fresh(page);
    for (const panel of ['down', 'up']) {
      if (panel === 'up') await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', panel);
      at = await pictureAt(page, 0.8, 0.5);
      await page.mouse.click(at.x, at.y);
      at = await pictureAt(page, A_STILL[0], 0.5);
      await page.mouse.click(at.x - 8, at.y);
      await page.waitForTimeout(600);
      await expect(screen(page)).toHaveAttribute('data-panel', panel);
      expect(await selected(page)).toBeFalsy();
    }
    // Inside the mouse's padding (4 px left of A): A's event.
    at = await pictureAt(page, A_STILL[0], 0.5);
    await page.mouse.click(at.x - 4, at.y);
    await expect(screen(page)).toHaveAttribute('data-selected-event', first.id);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a tap on a box opens its event at once; a finger reaches 10 px past a box', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser, true);

    // 8 px left of A: inside a finger's 10 px, so A's event.
    await fresh(page);
    let at = await pictureAt(page, A_STILL[0], 0.5);
    await page.touchscreen.tap(at.x - 8, at.y);
    await expect(screen(page)).toHaveAttribute('data-selected-event', first.id);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');

    // Inside A, 8 px below B: the box it is inside wins over B's padding.
    const { b } = await fresh(page);
    at = await pictureAt(page, b.picture[0] + b.picture[2] / 2, b.picture[1] + b.picture[3]);
    await page.touchscreen.tap(at.x, at.y + 8);
    await expect(screen(page)).toHaveAttribute('data-selected-event', first.id);

    // On B: B's event.
    const { b: now } = await fresh(page);
    at = await pictureAt(page, now.picture[0] + now.picture[2] / 2, now.picture[1] + now.picture[3] / 2);
    await page.touchscreen.tap(at.x, at.y);
    await expect(screen(page)).toHaveAttribute('data-selected-event', second.id).catch(async (error: unknown) => {
      const probe = await page.evaluate(() => (window as TestWindow).swCameraProbe?.('live') ?? null);
      console.log('tap', JSON.stringify({ at, b: now, boxes: probe?.boxes.map(({ identity, picture, canvas, label, alpha }) => ({ identity, picture, canvas, label, alpha })),
        width: probe?.width, incidents: await listObjectIncidents(fixture, id) }));
      throw error;
    });

    // Outside every box: a finger's tap shows the timeline, once the buttons are there.
    await fresh(page);
    at = await pictureAt(page, 0.8, 0.5);
    if ((await screen(page).getAttribute('data-overlay')) === 'hidden') await page.touchscreen.tap(at.x, at.y);
    await page.touchscreen.tap(at.x, at.y);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    expect(await selected(page)).toBeFalsy();
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a press whose lookup is still out when another event is picked does nothing when the answer comes', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    const row = page.locator(`[data-event-row="${second.id}"]`);
    await expect(row).toBeVisible({ timeout: 20_000 });
    await settledPicture(page);
    await scene(page);

    // A press on A, outside B: A's event ended long ago, so its lookup reaches the server for A's track, held here.
    const heldTrack: { release?: () => Promise<void> } = {};
    await page.route('**/v0/tracks/**', (route) => {
      heldTrack.release = () => route.continue().catch(() => {});
    });
    const at = await pictureAt(page, 0.48, 0.72);
    await page.mouse.click(at.x, at.y);
    await expect.poll(() => heldTrack.release !== undefined, { message: 'the press asked for its track' }).toBe(true);

    // Another event picked from the list while it waits; then the server answers.
    await row.click();
    await expect(screen(page)).toHaveAttribute('data-selected-event', second.id);
    await heldTrack.release!();
    await page.waitForTimeout(1_000);
    await expect(screen(page)).toHaveAttribute('data-selected-event', second.id);
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a viewer who may watch live but not play recordings: a press on a box does nothing, and no recording opens', async ({ browser }) => {
    test.setTimeout(120_000);
    const viewer = randomUUID();
    await fixture.user(viewer, { role: 'viewer', name: 'Live only', grants: [{ camera_id: id, live: true, playback: false }] });
    const { context, page, errors } = await open(browser, false, await fixture.sessionCookie(viewer));
    const tracks: string[] = [];
    page.on('request', (request) => {
      if (/\/v0\/(tracks|incidents)\b/.test(new URL(request.url()).pathname)) tracks.push(request.url());
    });

    // On B, whose event is open: nothing, as a click anywhere on the picture.
    const { b } = await fresh(page);
    const at = await pictureAt(page, b.picture[0] + b.picture[2] / 2, b.picture[1] + b.picture[3] / 2);
    const asked = tracks.length;
    await page.mouse.click(at.x, at.y);
    await page.waitForTimeout(1_000);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    expect(await selected(page)).toBeFalsy();
    await expect(screen(page)).toHaveAttribute('data-playback', 'live');
    expect(tracks.slice(asked).filter((url) => url.includes('/v0/tracks/')), 'no lookup of the box’s track').toEqual([]);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('grants going stale end a pending press, and a press while they are not current does nothing', async ({ browser }) => {
    test.setTimeout(150_000);
    const viewer = randomUUID();
    const grants = (playback: boolean) => [{ camera_id: id, live: true, playback }];
    const created = await fixture.user(viewer, { role: 'viewer', name: 'Losing playback', grants: grants(true) });
    const { context, page, errors } = await open(browser, false, await fixture.sessionCookie(viewer));
    await fresh(page);
    // From here the page's fresh read of its session waits: after a mirror reset its grants stay not current.
    const heldSession: { release: (() => Promise<void>)[] } = { release: [] };
    await page.route('**/v0/session', (route) => { heldSession.release.push(() => route.continue().catch(() => {})); });
    const heldTrack: { release?: () => Promise<void> } = {};
    await page.route('**/v0/tracks/**', (route) => { heldTrack.release = () => route.continue().catch(() => {}); });

    // A press on A, whose lookup waits on the server; playback is taken away meanwhile, which resets the mirror.
    const pressedAt = Date.now();
    let at = await pictureAt(page, 0.48, 0.72);
    await page.mouse.click(at.x, at.y);
    await expect.poll(() => heldTrack.release !== undefined, { message: 'the press asked for its track', intervals: [20] }).toBe(true);
    await fixture.user(viewer, { role: 'viewer', name: 'Losing playback', grants: grants(false) }, created.etag ?? '"1"');
    await expect.poll(() => heldSession.release.length, { message: 'the grants went stale: the page reads its session again', intervals: [20] }).toBeGreaterThan(0);
    const staleAfterMs = Date.now() - pressedAt;
    await heldTrack.release!();
    await page.waitForTimeout(1_000);
    // Nothing opened, and the press on a box did not toggle the panel either.
    expect(await selected(page)).toBeFalsy();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await expect(screen(page)).toHaveAttribute('data-playback', 'live');
    // Only a test of the grants if they went stale inside the press's budget (otherwise the budget ended it).
    expect(staleAfterMs, 'the grants went stale while the press was still waiting').toBeLessThan(1_500);

    // A press while the grants are not current: nothing, with no lookup.
    const { b } = await scene(page);
    let lookups = 0;
    page.on('request', (request) => { if (request.url().includes('/v0/tracks/')) lookups++; });
    at = await pictureAt(page, b.picture[0] + b.picture[2] / 2, b.picture[1] + b.picture[3] / 2);
    await page.mouse.click(at.x, at.y);
    await page.waitForTimeout(800);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    expect(await selected(page)).toBeFalsy();
    expect(lookups, 'no lookup of the box’s track').toBe(0);
    for (const release of heldSession.release) await release();
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a frame step ends a pending press: the player keeps its event when the lookup answers late', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/events?ev=${second.id}`);
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    await scene(page, 'recorded', 45_000);
    const heldTrack: { release?: () => Promise<void> } = {};
    await page.route('**/v0/tracks/**', (route) => { heldTrack.release = () => route.continue().catch(() => {}); });
    // A press on A (its event ended long before this clip), then `.` while its lookup waits on the server.
    const at = await pictureAt(page, 0.48, 0.72);
    await page.mouse.click(at.x, at.y);
    await expect.poll(() => heldTrack.release !== undefined, { message: 'the press asked for its track', intervals: [20] }).toBe(true);
    await page.keyboard.press('.');
    await heldTrack.release!();
    await page.waitForTimeout(1_000);
    expect(new URL(page.url()).searchParams.get('ev')).toBe(second.id);
    expect(errors).toEqual([]);
    await context.close();
  });

  test('live, the still box is faint, with no label unless Viewing asks for it, then as faint as the box', async ({ browser }) => {
    const { context, page, errors } = await open(browser);
    const quiet = await fresh(page);
    expect(quiet.a.alpha).toBeCloseTo(0.45, 2);
    expect(quiet.a.label).toBeNull();
    expect(quiet.b.label!.alpha).toBe(1);
    const viewing = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...viewing.value.value, not_moving_labels: 'on' }, { 'If-Match': viewing.etag ?? '' });
    const { a, b } = await fresh(page);
    expect(a.alpha).toBeCloseTo(0.45, 2);
    expect(a.label).not.toBeNull();
    expect(a.label!.alpha).toBeCloseTo(0.45, 2);
    expect(a.labelInk).toBe(true);
    expect(b.alpha).toBe(1);
    expect(b.label!.alpha).toBe(1);
    expect(b.labelInk).toBe(true);
    const asked = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', viewing.value.value, { 'If-Match': asked.etag ?? '' });
    expect(errors).toEqual([]);
    await context.close();
  });

  test('the events player draws its event’s tracks in full and every other track faint and unlabelled', async ({ browser }) => {
    test.setTimeout(90_000);
    const { context, page, errors } = await open(browser);
    await page.goto(`${fixture.origin}/events?ev=${second.id}`);
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    // B fades in where it first appears in the clip: read once it is in full.
    let drawn = await scene(page, 'recorded', 45_000);
    for (const until = Date.now() + 15_000; drawn.b.alpha < 1 && Date.now() < until; await page.waitForTimeout(150)) drawn = await scene(page, 'recorded');
    const { a, b } = drawn;
    expect(b.alpha).toBe(1);
    expect(b.label).not.toBeNull();
    expect(a.alpha).toBeCloseTo(0.45, 2);
    // Still boxes keep their label elsewhere (the test above); in the player a track of another event has none.
    expect(a.label).toBeNull();
    expect(errors).toEqual([]);
    await context.close();
  });

  test('a snapshot has the boxes in their colour only when boxes are on and the setting is on', async ({ browser }) => {
    test.setTimeout(120_000);
    const { context, page, errors } = await open(browser);
    // Keep each snapshot the page makes, and let no link start a download.
    await page.addInitScript(() => {
      const w = window as TestWindow;
      w.__swBlobs = [];
      const make = URL.createObjectURL.bind(URL);
      URL.createObjectURL = (object: Blob | MediaSource) => {
        if (object instanceof Blob && object.type === 'image/png') w.__swBlobs!.push(object);
        return make(object);
      };
      const click = HTMLAnchorElement.prototype.click;
      HTMLAnchorElement.prototype.click = function (this: HTMLAnchorElement) {
        if (this.hasAttribute('download')) return;
        return click.call(this);
      };
    });

    /** Pixels in the person colour in B's area of the next snapshot (and a margin for its line and label). */
    const shot = async (b: Rect) => {
      const before = await page.evaluate(() => (window as TestWindow).__swBlobs!.length);
      await page.locator('[data-snapshot]').click();
      await expect.poll(() => page.evaluate(() => (window as TestWindow).__swBlobs!.length)).toBe(before + 1);
      return page.evaluate(async ({ rect, colour }) => {
        const blobs = (window as TestWindow).__swBlobs!;
        const bitmap = await createImageBitmap(blobs[blobs.length - 1]);
        const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
        const context = canvas.getContext('2d')!;
        context.drawImage(bitmap, 0, 0);
        bitmap.close();
        const x0 = Math.max(0, Math.floor((rect[0] - 0.03) * canvas.width)), y0 = Math.max(0, Math.floor((rect[1] - 0.06) * canvas.height));
        const x1 = Math.min(canvas.width, Math.ceil((rect[0] + rect[2] + 0.03) * canvas.width));
        const y1 = Math.min(canvas.height, Math.ceil((rect[1] + rect[3] + 0.03) * canvas.height));
        const data = context.getImageData(x0, y0, x1 - x0, y1 - y0).data;
        let count = 0;
        for (let i = 0; i < data.length; i += 4) {
          if (Math.abs(data[i] - colour[0]) <= 12 && Math.abs(data[i + 1] - colour[1]) <= 12 && Math.abs(data[i + 2] - colour[2]) <= 12) count++;
        }
        return count;
      }, { rect: b, colour: PERSON });
    };

    // The Snapshot button is in the dock: the panel up (T).
    await fresh(page);
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'up');
    const { b } = await scene(page);
    const off = await shot(b.picture);
    await page.locator('[data-boxes-button]').click();
    await page.locator('[data-boxes-setting="snapshotBoxes"]').check();
    await page.keyboard.press('Escape');
    const on = await shot((await scene(page)).b.picture);
    // Boxes off (B) with the setting still on: none drawn on screen, none in the snapshot.
    await page.keyboard.press('b');
    await expect.poll(() => page.evaluate(async () => (await (window as TestWindow).swCameraProbe?.('live'))?.boxes.length ?? 0)).toBe(0);
    const hidden = await shot(b.picture);
    console.log('person-colour pixels near B', JSON.stringify({ off, on, hidden }));
    expect(on).toBeGreaterThan(off + 40);
    expect(hidden).toBeLessThanOrEqual(off + 5);
    expect(errors).toEqual([]);
    await context.close();
  });
});
