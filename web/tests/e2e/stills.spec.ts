import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Stills between events: the preview card over a gap and the picture paused in one show the server's
// stored still nearest the time. Against a server with one simulated camera and its test analysis (`{ analysis: true }`),
// whose decoder makes generated grey pictures, so its stored stills are generated pictures, never frames of a clip. The
// camera records continuously, then records nothing for 100 s while it stays enabled (its video still arrives, so
// stills keep being stored), then records again: a gap with stills in it. 100 s because the track loads a day's
// coverage in at most 2,048 buckets (about 42 s each), so a shorter gap is not drawn as one.
//
// Every context goes through useLoopbackApp before its first page, and every browser is the project's
// (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or attaches a picture,
// screenshot or canvas export: checks are on numbers and words read in the page (data attributes, the screen's
// timeline readout with its stills counters, text), and on one pixel read from a canvas a generated still was drawn
// on (grey, never a frame of a clip). Snapshot's download is cancelled once its name is read. Input is real browser
// input (Playwright's mouse and keyboard).

const S = 1_000_000;

type StillsReadout = {
  card: { asked: number; answered: number; coalesced: number; forUs: number | null; pictureUs: number | null; timers: number };
  gap: { asked: number; pictureUs: number | null; stepping: number | null; steppedLane: number; stopAtUs: number | null; handoff: boolean; shown: number | null; timers: number };
  store: { windows: number[]; fetched: number[]; hits: number; outstanding: number };
  /** HTTP requests for stills under way, a listing the card and the picture share counted once. */
  inFlight: number;
};
type Readout = {
  earliestUs: number | null; nowUs: number; serverNowUs: number; daysLoaded: number; runsInView: number; inFlight: number; status: string;
  view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number };
  playback: {
    kind: string; pictureUs: number | null; playheadUs: number | null;
    gap: { atUs: number; nextUs: number | null; playing: boolean; startUs?: number; endUs?: number; id?: number } | null;
  };
  shown: { kind: string; timeUs: number | null };
  stills: StillsReadout | null;
};
type TestWindow = Window & { swCameraTimeline?: () => Readout; swCameraPicture?: () => { stats: { drawn: number } | null }; __cspViolations?: string[] };

const screen = (page: Page) => page.locator('[data-camera-screen]');
const track = (page: Page) => page.locator('[data-camera-dock] .sw-gestures');
const layer = (page: Page) => page.locator('[data-camera-dock] .sw-card-layer');
const readout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));

/** The time of day in the server's time zone, as the screen writes it. */
async function clock(page: Page, us: number) {
  return page.evaluate(async (at) => {
    const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
    return new Intl.DateTimeFormat('en-GB', { timeZone: info.timezone, hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })
      .format(new Date(Math.floor(at / 1000)));
  }, us);
}

/**
 * Drags the track so the playhead goes from where it is to `targetUs`, holding the button at the end unless `up`;
 * gives where the mouse ended.
 */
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

/**
 * The middle pixel of a canvas a still is drawn on, as [r, g, b]: the fixture's stills are generated grey pictures
 * (luma 80, neutral chroma), so a drawn still reads grey and clearly lighter than the black the canvas is cleared to.
 */
async function middlePixel(page: Page, selector: string) {
  return page.locator(selector).evaluate((canvas: HTMLCanvasElement) => {
    const data = canvas.getContext('2d')!.getImageData(Math.floor(canvas.width / 2), Math.floor(canvas.height / 2), 1, 1).data;
    return [data[0], data[1], data[2]];
  });
}
function expectGrey([r, g, b]: number[], where: string) {
  expect(Math.max(r, g, b) - Math.min(r, g, b), `${where}: a grey pixel`).toBeLessThanOrEqual(12);
  expect(r, `${where}: drawn, not the black around it`).toBeGreaterThanOrEqual(40);
}

/** Samples the screen's count of still requests under way every 20 ms; the returned call gives the most seen. */
async function sampleInFlight(page: Page) {
  await page.evaluate(() => {
    const w = window as TestWindow & { __stillsMost?: number; __stillsSampler?: number };
    w.__stillsMost = 0;
    w.__stillsSampler = window.setInterval(() => {
      const n = (w.swCameraTimeline?.().stills?.inFlight) ?? 0;
      w.__stillsMost = Math.max(w.__stillsMost ?? 0, n);
    }, 20);
  });
  return () => page.evaluate(() => {
    const w = window as TestWindow & { __stillsMost?: number; __stillsSampler?: number };
    window.clearInterval(w.__stillsSampler);
    return w.__stillsMost ?? 0;
  });
}

/** The still in `stills` nearest `atUs` inside the gap within 15 s, the earlier on ties. */
function nearest(stills: number[], atUs: number, gap: { fromUs: number; toUs: number }) {
  let best: number | null = null;
  for (const s of stills) {
    if (s < gap.fromUs || s >= gap.toUs || Math.abs(s - atUs) > 15 * S) continue;
    if (best === null || Math.abs(s - atUs) < Math.abs(best - atUs)) best = s;
  }
  return best;
}

test.describe('stills between events', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  /** Nothing recorded between these times; the camera's video kept arriving. */
  const gap = { fromUs: 0, toUs: 0 };
  /** The stills the server stored well inside the gap. */
  let stills: number[] = [];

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
    // Well inside the gap, away from where the recording stopped and started again.
    const listed = await fixture.api<{ times_us: number[] }>('GET', `/cameras/${id}/pictures?start_us=${gap.fromUs + 4 * S}&end_us=${gap.toUs - 4 * S}`);
    stills = listed.value.times_us;
    expect(stills.length, 'the server stored stills while it recorded nothing').toBeGreaterThanOrEqual(3);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  /** Opens the camera with the panel up at 5 min, its coverage loaded and the gap's end in the past. */
  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()); });
    await page.addInitScript(() => {
      const w = window as TestWindow;
      w.__cspViolations = [];
      document.addEventListener('securitypolicyviolation', (event) => w.__cspViolations!.push(`${event.violatedDirective}: ${event.blockedURI}`));
    });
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
    return async (where: string) => {
      const violations = await page.evaluate(() => (window as TestWindow).__cspViolations ?? []);
      expect({ violations, errors }, where).toEqual({ violations: [], errors: [] });
    };
  }

  test('the card over the gap shows the stored still nearest its time, with the still’s own time and the gap’s span', async ({ context, page }) => {
    const policy = await open(context, page);
    const target = stills[1] + 2 * S;
    const held = await dragTo(page, target, false);
    await expect(layer(page)).toHaveAttribute('data-card-up', 'true');
    await expect(layer(page)).toHaveAttribute('data-card-state', 'gap');
    await expect(layer(page).locator('[data-part="label"]')).toHaveText('No video');
    // The still shown is the one nearest the card's time, in the gap; its time is written on it.
    const cardUs = Number(await layer(page).getAttribute('data-card-time-us'));
    const expected = nearest(stills, cardUs, gap);
    expect(expected, 'a still within 15 s of the card time').not.toBeNull();
    await expect(layer(page).locator('[data-part="still"]')).toHaveText(`Still · ${await clock(page, expected!)}`);
    await expect(layer(page).locator('.card-still')).toHaveAttribute('data-card-still', String(expected));
    await expect(layer(page).locator('.card-still')).toHaveClass(/\bshown\b/);
    await expect(layer(page).locator('.card-still [data-still-canvas]')).toHaveAttribute('data-still-drawn', 'true');
    expectGrey(await middlePixel(page, '[data-camera-dock] .sw-card-layer .card-still [data-still-canvas]'), 'the card’s still');
    // The gap's span stays in the detail; the time is the card's own.
    await expect(layer(page).locator('[data-part="detail"]')).toHaveText(/^\d\d:\d\d–\d\d:\d\d · (\d+m )?\d+s$/);
    await expect(layer(page).locator('[data-part="time"]')).toHaveText(await clock(page, cardUs));
    // One window of times and one still asked; nothing in flight once shown.
    let r = (await readout(page)).stills!;
    expect(r.inFlight).toBe(0);
    expect(r.store.fetched).toContain(expected);
    // On through the gap, a second at a time with the button held (to the left is later): each position finds its
    // still, never with two requests at once, and the card ends on the still nearest where it stops.
    const t0 = await readout(page);
    const pxPerS = (t0.view.widthPx / t0.view.spanUs) * S;
    const flights: number[] = [];
    for (let i = 1; i <= 6; i++) {
      await page.mouse.move(held.x - i * pxPerS, held.y);
      flights.push((await readout(page)).stills!.inFlight);
    }
    expect(Math.max(...flights)).toBeLessThanOrEqual(1);
    await page.waitForTimeout(300);
    const endUs = Number(await layer(page).getAttribute('data-card-time-us'));
    const last = nearest(stills, endUs, gap);
    if (last !== null) await expect(layer(page).locator('.card-still')).toHaveAttribute('data-card-still', String(last));
    await page.mouse.up();
    r = (await readout(page)).stills!;
    expect(r.card.timers).toBe(0);
    await policy('after the drag');
  });

  test('paused in the gap the screen shows the still nearest the seek inside the lane’s gap, marked, with the clock on its time; the step keys move between stills and play goes on to the footage', async ({ context, page }) => {
    const policy = await open(context, page);
    await dragTo(page, stills[1] + 3 * S, true);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    const still = page.locator('[data-gap-still]');
    await expect(still).toBeVisible();
    // The still expected from where the seek actually landed, inside the lane's exact gap (its Gap notice).
    const landed = await readout(page);
    const edges = { fromUs: landed.playback.gap!.startUs!, toUs: landed.playback.gap!.endUs! };
    const stopAt = landed.stills!.gap.stopAtUs!;
    const all = (await fixture.api<{ times_us: number[] }>('GET', `/cameras/${id}/pictures?start_us=${edges.fromUs}&end_us=${edges.toUs}`)).value.times_us;
    const first = nearest(all, stopAt, edges)!;
    expect(first, 'a still within 15 s of the seek').not.toBeNull();
    await expect(still).toHaveAttribute('data-gap-still', String(first));
    // The playhead and the clock move onto the still's time; the screen says a still is on screen, and its time.
    await expect(screen(page)).toHaveAttribute('data-playhead-us', String(first));
    await expect(page.locator('[data-dock-time]')).toHaveText(await clock(page, first));
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'still');
    await expect(screen(page)).toHaveAttribute('data-picture-us', String(first));
    await expect(page.locator('[data-still-chip]')).toHaveText(/^\s*Small still · no video here\s*$/);
    await expect(page.locator('[data-zoom-announcement]')).toHaveText(`Still from ${await clock(page, first)}, no video here`);
    // The stream chip describes the lane's picture, which is not on screen: it is hidden while the still chip is.
    await expect(page.locator('[data-stream-chip]')).toHaveCount(0);
    await expect(still.locator('[data-still-canvas]')).toHaveAttribute('data-still-drawn', 'true');
    expectGrey(await middlePixel(page, '[data-gap-still] [data-still-canvas]'), 'the paused still');
    // The gap's words at the picture's foot, without a headline: the next footage and play.
    const message = page.locator('[data-playback-message="gap"]');
    await expect(message).toHaveAttribute('data-still', 'shown');
    await expect(message.locator('.headline')).toHaveCount(0);
    await expect(message.locator('.detail')).toHaveText(/^Next footage \d\d:\d\d:\d\d · press play$/);
    // The held picture is still there under the still, dimmed.
    await expect(page.locator('[data-recorded-canvas]')).toHaveClass(/\bdimmed\b/);

    // Snapshot saves the still with the camera's text drawn into it, as a PNG named with the still's own time; the download is cancelled once named.
    const downloading = page.waitForEvent('download');
    await page.keyboard.press('s');
    const download = await downloading;
    const stamp = (await clock(page, first)).replaceAll(':', '-');
    expect(download.suggestedFilename()).toMatch(new RegExp(` \\d{4}-\\d\\d-\\d\\d ${stamp}\\.png$`));
    await download.cancel();
    await expect(page.locator('[data-toast-said]')).toHaveText(`Saved a still from ${await clock(page, first)} · 320 px`);
    // Save clip says what it saves while a still is shown.
    await page.keyboard.press('e');
    await expect(page.locator('[data-save-head]')).toHaveText('Save the recorded video around this time');
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-dock-menu="save"]')).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap');
    await page.locator('main[data-screen]').focus();

    // Zoom works on the still as on a paused picture: it stays, zoomed, with the Reset chip.
    const apple = await page.evaluate(() => /Mac|iPhone|iPad/.test(navigator.platform));
    await page.keyboard.press(apple ? 'Meta+ArrowUp' : 'Control+ArrowUp');
    await expect(page.locator('[data-zoom-reset]')).toBeVisible();
    await expect(still).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-zoom-reset]')).toHaveCount(0);

    // `.` goes to the next still, `,` back; the playhead follows each still as it lands, and each is said.
    const index = all.indexOf(first);
    await page.keyboard.press('.');
    await expect(still).toHaveAttribute('data-gap-still', String(all[index + 1]));
    await expect(screen(page)).toHaveAttribute('data-playhead-us', String(all[index + 1]));
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap');
    await expect(page.locator('[data-zoom-announcement]')).toHaveText(`Still from ${await clock(page, all[index + 1])}, no video here`);
    await page.keyboard.press(',');
    await page.keyboard.press(',');
    await expect(still).toHaveAttribute('data-gap-still', String(all[index - 1]));
    await expect(screen(page)).toHaveAttribute('data-playhead-us', String(all[index - 1]));
    await expect(page.locator('[data-dock-time]')).toHaveText(await clock(page, all[index - 1]));
    const r = (await readout(page)).stills!;
    expect(r.gap.steppedLane, 'every step found its still').toBe(0);

    // Play goes on to the next footage, as before: the still goes, and the clock shows the picture uncovered.
    const nextUs = (await readout(page)).playback.gap!.nextUs!;
    expect(nextUs).toBeGreaterThan(all[all.length - 1]);
    await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-playback', /^(playing|following)$/, { timeout: 15_000 });
    await expect(still).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'recorded');
    await expect.poll(async () => Number(await screen(page).getAttribute('data-picture-us'))).toBeGreaterThanOrEqual(nextUs);
    expect((await readout(page)).stills!.inFlight).toBe(0);
    // The still's words leave the polite region with it, so coming back to the same still says it again.
    await expect(page.locator('[data-zoom-announcement]')).toHaveText('');
    const again = all[index - 1];
    await dragTo(page, again, true);
    await expect(still).toHaveAttribute('data-gap-still', String(again), { timeout: 15_000 });
    await expect(page.locator('[data-zoom-announcement]')).toHaveText(`Still from ${await clock(page, again)}, no video here`);
    await policy('after play');
  });

  test('a slow still is cancelled before the next is asked, and nothing is left running when the card or the screen goes', async ({ context, page }) => {
    const policy = await open(context, page);
    // Every still request is held 4.5 s at the browser's side, past the 3 s an answer is waited for. The counts are
    // the browser's own: a request is outstanding from its start until it finishes or fails (a cancelled one fails).
    const isStill = (url: string) => /\/v0\/cameras\/[^/]+\/picture\?/.test(url);
    const net = { open: 0, most: 0, started: 0, failed: 0 };
    page.on('request', (request) => {
      if (!isStill(request.url())) return;
      net.open++;
      net.started++;
      net.most = Math.max(net.most, net.open);
    });
    page.on('requestfinished', (request) => { if (isStill(request.url())) net.open--; });
    page.on('requestfailed', (request) => {
      if (!isStill(request.url())) return;
      net.open--;
      net.failed++;
    });
    await page.route(/\/v0\/cameras\/[^/]+\/picture\?/, async (route) => {
      await sleep(4_500);
      await route.continue().catch(() => undefined);
    });

    const most = await sampleInFlight(page);
    const held = await dragTo(page, stills[1] + 2 * S, false);
    await expect(layer(page)).toHaveAttribute('data-card-state', 'gap');
    await expect.poll(() => net.started, { timeout: 10_000 }).toBe(1);
    expect((await readout(page)).stills!.inFlight).toBe(1);
    // On to another still while the first is held: it waits; after 3 s the first is cancelled, then it is asked.
    const t = await readout(page);
    const pxPerS = (t.view.widthPx / t.view.spanUs) * S;
    await page.mouse.move(held.x - 30 * pxPerS, held.y);
    await expect.poll(() => net.failed, { timeout: 10_000 }).toBe(1);
    await expect.poll(() => net.started, { timeout: 10_000 }).toBe(2);
    expect(net.open).toBe(1);
    await expect.poll(async () => (await readout(page)).stills!.inFlight).toBe(1);
    // While the card asked, never two of its requests at once, by the screen's own count (Chrome reports a request
    // cancelled while the route holds it only when the hold ends, so the browser's count overlaps the next one there).
    expect(await most(), 'never two of the card’s still requests at once').toBe(1);
    // The card goes with the release: what it asked for is cancelled.
    await page.mouse.up();
    await expect.poll(() => net.failed, { timeout: 10_000 }).toBe(2);
    // The seek lands in the gap and the paused picture asks for its still; the screen goes while it is held.
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect.poll(() => net.started, { timeout: 10_000 }).toBe(3);
    await expect.poll(async () => (await readout(page)).stills!.inFlight).toBe(1);
    await policy('before leaving');
    // Esc closes the panel first (the paused picture is the screen's, so its request stays), then leaves the screen.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-camera-dock]')).toHaveCount(0);
    await page.keyboard.press('Escape');
    await expect(screen(page)).toHaveCount(0);
    await expect.poll(() => net.open, { timeout: 10_000 }).toBe(0);
    expect(net.failed).toBe(3);
  });

  test('closing the panel with the keyboard under a card that stays up cancels the card’s still request', async ({ context, page }) => {
    const policy = await open(context, page);
    // Paused late in the gap first, its still in. The drag comes from later times, so the card fetched stills only
    // between the gap's end and there: the earlier still the pointer will rest on is not in hand yet.
    const pausedAt = stills[stills.length - 2];
    expect(pausedAt - stills[1], 'room between the paused still and the hovered one').toBeGreaterThan(20 * S);
    await dragTo(page, pausedAt + 2 * S, true);
    await expect(page.locator('[data-gap-still] [data-still-canvas]')).toHaveAttribute('data-still-drawn', 'true', { timeout: 15_000 });
    const isStill = (url: string) => /\/v0\/cameras\/[^/]+\/picture\?/.test(url);
    const net = { open: 0, started: 0, failed: 0 };
    page.on('request', (request) => { if (isStill(request.url())) { net.open++; net.started++; } });
    page.on('requestfinished', (request) => { if (isStill(request.url())) net.open--; });
    page.on('requestfailed', (request) => { if (isStill(request.url())) { net.open--; net.failed++; } });
    await page.route(/\/v0\/cameras\/[^/]+\/picture\?/, async (route) => {
      await sleep(4_500);
      await route.continue().catch(() => undefined);
    });
    // The pointer rests over another part of the gap (no button): the hover card asks for that still, and is held.
    const t = await readout(page);
    const box = (await track(page).boundingBox())!;
    const hoverUs = stills[1];
    await page.mouse.move(box.x + ((hoverUs - t.view.startUs) / t.view.spanUs) * t.view.widthPx, box.y + box.height / 2);
    await expect(layer(page)).toHaveAttribute('data-card-up', 'true');
    await expect(layer(page)).toHaveAttribute('data-card-state', 'gap');
    await expect.poll(() => net.started, { timeout: 10_000 }).toBe(1);
    // Esc closes the panel; the pointer stays where it was.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-camera-dock]')).toHaveCount(0);
    // Cancelled at once by the screen's own count, well inside the 4.5 s hold; and nothing left open in the browser
    // (Chrome reports a request cancelled under a route's hold as finished once the hold ends, WebKit as failed).
    await expect.poll(async () => (await readout(page)).stills!.inFlight, { timeout: 2_000 }).toBe(0);
    await expect.poll(() => net.open, { timeout: 10_000 }).toBe(0);
    expect((await readout(page)).stills!.card.timers).toBe(0);
    await policy('after the panel closed');
  });
});
