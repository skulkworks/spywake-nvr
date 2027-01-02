import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type CDPSession, type Cookie, type Download, type Page, type Request } from '@playwright/test';
import type { IncidentItem, Info } from '../../src/lib/sw/api';
import { buildTrackItems, type ClusterPill, type TimelineEvent } from '../../src/ui/timeline/events';
import type { PointerKind } from '../../src/ui/timeline/sizes';
import { createTimelineView } from '../../src/ui/timeline/view';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The timeline dock's transport: the 30 s jumps and their hold menu, the keys, the day control and its
// calendar, Go live, the speed, Snapshot and Save clip. Against a server with simulated cameras; every context goes
// through useLoopbackApp before its first page, and every browser is the project's (playwright.config.ts), so nothing
// outside 127.0.0.1 is contacted.
//
// Pictures: nothing here opens, decodes, attaches or keeps a picture of a camera. A snapshot's download is read as a
// stream for its length, its PNG signature and the width and height in its IHDR chunk; a saved clip's for its length
// and the 'ftyp' box name. Neither is written anywhere by the test: Playwright's own copy goes with the context.
// Every other check is on numbers and words read in the page (the screen's data attributes, its timeline readout,
// element state, text and geometry) and on the requests the page made.
//
// Downloads in WebKit: Playwright's WebKit starts no download for a link with the download attribute to a same-origin
// address on this loopback server (no request is made, with or without the test's request routing, even for
// /v0/info), while blob addresses (snapshots) download. So in WebKit the Save clip test checks the link the page
// hands the browser (address and file name) and the export's answer to the page's HEAD, and only Chrome also reads
// the downloaded clip. Whether Safari, with the server's certificate trusted, saves the clip is not checked here.
//
// Input: clicks, holds, right-clicks and keys are real browser input (Playwright's mouse and keyboard) in both
// browsers. Nothing is dispatched.
//
// Not here, and why: the Go live count's badge needs events opened since leaving live, which camera-events.spec
// covers with the server's test analysis (its "Go live · N" text is unchanged; the badge only draws the count); a
// format change inside a clip needs a camera that changes codec or size while recording, which the fixture's
// cameras do not do, so its 409 is answered by the test itself, from the server's headers (camera-save.test.ts and
// the server's own tests cover the rest); 410 needs pruned footage,
// and the server keeps its newest hour (camera-save.test.ts covers the words).

type Readout = {
  earliestUs: number | null; serverNowUs: number; live: boolean; daysLoaded: number; runsInView: number; inFlight: number; status: string;
  view: { startUs: number; spanUs: number; playheadUs: number; widthPx: number }; nowUs: number;
  playback: { kind: string; pictureUs: number | null; playheadUs: number | null };
  events: { trackEvents: number };
};
type TestWindow = Window & {
  swCameraTimeline?: () => Readout;
  swCameraTimelineCounters?: { screenTimersAlive: number };
  swCameraPicture?: () => { stream: string | null; stats: { drawn: number; width: number; height: number } | null };
  __cspViolations?: string[];
  __downloadLinks?: { href: string; download: string }[];
};

const S = 1_000_000;
const MIN = 60 * S;
const screen = (page: Page) => page.locator('[data-camera-screen]');
const dock = (page: Page) => page.locator('[data-camera-dock]');
const track = (page: Page) => page.locator('[data-camera-dock] .sw-gestures');
const menu = (page: Page, name: string) => page.locator(`[data-dock-menu="${name}"]`);
const toast = (page: Page) => page.locator('[data-dock-toast]');
const downloadLinks = (page: Page) => page.evaluate(() => (window as TestWindow).__downloadLinks ?? []);
const readout = async (page: Page) => (await page.evaluate(() => (window as TestWindow).swCameraTimeline?.() ?? null))!;
const timelineMode = (page: Page) => screen(page).getAttribute('data-timeline');
/** The playback state, the picture time and the playhead, read together. */
const picture = (page: Page) => page.evaluate(() => {
  const root = document.querySelector('[data-camera-screen]')!;
  return { kind: root.getAttribute('data-playback') ?? '', pictureUs: Number(root.getAttribute('data-picture-us') || NaN), playheadUs: Number(root.getAttribute('data-playhead-us')) };
});

async function drawing(page: Page) {
  await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0), { timeout: 30_000 }).toBeGreaterThanOrEqual(3);
}

async function covered(page: Page) {
  await expect.poll(async () => {
    const t = await readout(page);
    return t !== null && t.daysLoaded >= 1 && t.runsInView >= 1 && t.inFlight === 0 && t.status === 'idle';
  }, { timeout: 20_000, message: 'no coverage from the server' }).toBe(true);
}

async function footageOlderThan(page: Page, ageUs: number) {
  await expect.poll(async () => {
    const t = await readout(page);
    return t?.earliestUs == null ? 0 : t.nowUs - t.earliestUs;
  }, { timeout: 90_000, message: 'the footage is not getting older' }).toBeGreaterThan(ageUs);
}

/** Collects content-policy violations, page errors and console errors from before the first page load. */
async function watch(page: Page, expectedStatus?: number) {
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() !== 'error') return;
    // The browser's own line for an answer the test asked for (a refused export) is not the page's error.
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(message.text());
    if (failed && Number(failed[1]) === expectedStatus && message.location().url.includes('/export?')) return;
    errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    // What the page hands the browser to save: each download link it clicks, its address and file name.
    const saved: { href: string; download: string }[] = [];
    w.__downloadLinks = saved;
    const click = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function (this: HTMLAnchorElement) {
      if (this.hasAttribute('download')) saved.push({ href: this.href, download: this.download });
      return click.call(this);
    };
  });
  return async (where: string) => {
    expect(await page.evaluate(() => (window as TestWindow).__cspViolations ?? []), where).toEqual([]);
    expect(errors, where).toEqual([]);
  };
}

/** The server's time zone and a time in it, as the dock writes it (HH:MM:SS) and as a file name writes it. */
async function zoned(page: Page, us: number) {
  return page.evaluate(async (at) => {
    const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
    const parts = Object.fromEntries(new Intl.DateTimeFormat('en-GB', {
      timeZone: info.timezone, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
    }).formatToParts(new Date(Math.floor(at / 1000))).map((p) => [p.type, p.value]));
    return { time: `${parts.hour}:${parts.minute}:${parts.second}`, file: `${parts.year}-${parts.month}-${parts.day} ${parts.hour}-${parts.minute}-${parts.second}` };
  }, us);
}

/** The camera's main stream size from its health (the server's probe of what the camera sends). */
async function mainSize(page: Page, id: string) {
  return page.evaluate(async (camera) => {
    const body = await (await fetch(`/v0/cameras/${camera}/health`)).json() as { value?: unknown };
    const health = (body.value ?? body) as { streams: { main: { probe: { width: number; height: number } | null } } };
    return { width: health.streams.main.probe!.width, height: health.streams.main.probe!.height };
  }, id);
}

/** Reads a download as a stream: its length and its first bytes. Nothing is written by the test. */
async function downloadBytes(download: Download, head = 32) {
  const stream = await download.createReadStream();
  let length = 0;
  const first: Buffer[] = [];
  let kept = 0;
  for await (const chunk of stream as AsyncIterable<Buffer>) {
    length += chunk.length;
    if (kept < head) { first.push(chunk.subarray(0, head - kept)); kept += Math.min(chunk.length, head - kept); }
  }
  return { length, head: Buffer.concat(first) };
}

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

/** A PNG's size from its header, never its picture: the signature, then the IHDR chunk's width and height. */
function pngSize(head: Buffer) {
  expect(head.subarray(0, 8).equals(PNG_SIGNATURE)).toBe(true);
  expect(head.subarray(12, 16).toString('latin1')).toBe('IHDR');
  return { width: head.readUInt32BE(16), height: head.readUInt32BE(20) };
}

/**
 * Runs `act` and waits for the playhead to land on `expected(before)` (within `toleranceUs`, a picture or two) with
 * the recorded picture there, or for live when `expected` gives 'live'.
 */
async function expectJump(page: Page, act: () => Promise<void>, expected: (before: Readout) => number | 'live', toleranceUs = S) {
  const before = await readout(page);
  const want = expected(before);
  await act();
  if (want === 'live') {
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live', { timeout: 10_000 });
    return;
  }
  await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
  await expect.poll(async () => Math.abs((await picture(page)).playheadUs - want), { timeout: 10_000 }).toBeLessThanOrEqual(toleranceUs);
  await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
  await expect.poll(async () => Math.abs((await picture(page)).pictureUs - want), { timeout: 10_000 }).toBeLessThanOrEqual(toleranceUs);
  // The status writes the picture's time.
  const shown = await picture(page);
  await expect(page.locator('[data-dock-time]')).toHaveText((await zoned(page, shown.pictureUs)).time);
}

/** The playhead from live or recorded, as the transport jumps from it: now while live. */
const from = (r: Readout) => (r.live ? r.serverNowUs : r.view.playheadUs);
/** A jump back, held at the oldest footage. */
const back = (r: Readout, us: number) => Math.max(from(r) - us, r.earliestUs!);

/**
 * A mouse drag on the track that moves the playhead to `targetUs` and lets go there, still (as camera-playback.spec).
 */
async function dragTo(page: Page, targetUs: number) {
  const t = await readout(page);
  const dx = ((t.view.playheadUs - targetUs) * t.view.widthPx) / t.view.spanUs;
  const box = (await track(page).boundingBox())!;
  const x = box.x + box.width * (dx > 0 ? 0.15 : 0.85);
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  for (let i = 1; i <= 12; i++) await page.mouse.move(x + (dx * i) / 12, y);
  await page.waitForTimeout(150);
  await page.mouse.up();
}

test.describe('the dock’s transport on the camera screen', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let ids: string[];
  /** Camera 2's footage stops at `gap.fromUs` and starts again after `gap.toUs` (the camera was turned off between). */
  const gap = { fromUs: 0, toUs: 0 };

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2);
    admin = await fixture.sessionCookie();
    ids = fixture.cameras.map((camera) => camera.id);
    // A gap of about 8 s in camera 2's footage, 15 s after it began.
    await new Promise((resolve) => setTimeout(resolve, 15_000));
    gap.fromUs = Date.now() * 1_000;
    await fixture.updateCamera(1, { enabled: false });
    await new Promise((resolve) => setTimeout(resolve, 8_000));
    gap.toUs = Date.now() * 1_000;
    await fixture.updateCamera(1, { enabled: true });
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  /** Opens camera `id` with the panel up at 5 min, once its footage is older than `ageUs`; keys go to the screen. */
  async function open(context: BrowserContext, page: Page, id: string, ageUs = 40 * S, width = 1440, expectedStatus?: number) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width, height: 900 });
    const policy = await watch(page, expectedStatus);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await drawing(page);
    await covered(page);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(5 * MIN));
    await footageOlderThan(page, ageUs);
    await page.locator('main[data-screen]').focus();
    return policy;
  }

  test('the 30 s buttons and the keys move the playhead by their step, held at the oldest footage; PgDn past now goes live', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 75 * S);
    // While live: forward and the speed have nothing to do.
    await expect(page.locator('[data-jump="forward"]')).toBeDisabled();
    await expect(page.locator('[data-speed]')).toBeDisabled();
    await expect(page.locator('[data-jump="back"]')).toBeEnabled();
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    await expectJump(page, () => page.keyboard.press('r'), (r) => back(r, 30 * S));
    await expectJump(page, () => page.keyboard.press('ArrowLeft'), (r) => back(r, 10 * S));
    await expectJump(page, () => page.keyboard.press('ArrowRight'), (r) => from(r) + 10 * S);
    await expect(page.locator('[data-jump="forward"]')).toBeEnabled();
    await expectJump(page, () => page.locator('[data-jump="forward"]').click(), (r) => from(r) + 30 * S);
    await expectJump(page, () => page.keyboard.press('Shift+ArrowLeft'), (r) => back(r, MIN));
    await expectJump(page, () => page.keyboard.press('Shift+ArrowRight'), (r) => (from(r) + MIN >= r.serverNowUs ? 'live' : from(r) + MIN));
    // PgUp: an hour back is before the oldest footage, so the playhead stops there.
    await expectJump(page, () => page.keyboard.press('PageUp'), (r) => back(r, 60 * MIN));
    expect((await readout(page)).view.playheadUs - (await readout(page)).earliestUs!).toBeLessThanOrEqual(S);
    // PgDn: an hour on is past now: live.
    await expectJump(page, () => page.keyboard.press('PageDown'), () => 'live');
    await expect(page.locator('[data-edge-chip]')).toBeVisible();
    // A key that repeats while held moves nothing more than the first press (no seek storm).
    await expectJump(page, () => page.keyboard.press('ArrowLeft'), (r) => back(r, 10 * S), 1.5 * S);
    const at = (await picture(page)).playheadUs;
    await page.keyboard.down('ArrowLeft');
    await page.keyboard.down('ArrowLeft');
    await page.keyboard.down('ArrowLeft');
    await page.keyboard.up('ArrowLeft');
    await expect.poll(async () => Math.abs((await picture(page)).playheadUs - (at - 10 * S)), { timeout: 10_000 }).toBeLessThanOrEqual(S);
    await page.waitForTimeout(500);
    expect(Math.abs((await picture(page)).playheadUs - (at - 10 * S))).toBeLessThanOrEqual(S);
    await policy('after the jumps');
  });

  test('a click on the button of an open menu closes it, with the focus on that button and nothing else done', async ({ context, page }) => {
    const policy = await open(context, page, ids[0], 60 * S);
    // At a recorded time, where forward and the speed have something to do, and paused.
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    if ((await screen(page).getAttribute('data-playback')) === 'playing') await page.locator('[data-play]').click();
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    const at = (await picture(page)).playheadUs;
    for (const [name, selector] of [['calendar', '[data-dock-day]'], ['span', '[data-span-button]'], ['speed', '[data-speed]'], ['save', '[data-save]'], ['more', '[data-more]'], ['back', '[data-jump="back"]'], ['forward', '[data-jump="forward"]']] as const) {
      const button = page.locator(selector);
      for (const press of ['pointer', 'click alone'] as const) {
        await button.click(name === 'back' || name === 'forward' ? { button: 'right' } : {});
        await expect(menu(page, name), name).toBeVisible();
        if (press === 'pointer') await button.click();
        else await button.evaluate((element: HTMLElement) => element.click());
        await expect(menu(page, name), `${name}, ${press}`).toHaveCount(0);
        await expect(button, `${name}, ${press}`).toBeFocused();
      }
    }
    await page.waitForTimeout(300);
    expect((await picture(page)).playheadUs).toBe(at);
    await policy('every menu closed by its button');
  });

  test('the hold menu: holding a 30 s button opens it without jumping, as does a right-click; Esc closes it; its steps jump', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 60 * S);
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    const at = (await picture(page)).playheadUs;
    // Hold back for 700 ms (the hold is 420 ms): the menu opens while the button is down; letting go jumps nowhere.
    const button = page.locator('[data-jump="back"]');
    const box = (await button.boundingBox())!;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await expect(menu(page, 'back')).toBeVisible({ timeout: 2_000 });
    await page.waitForTimeout(300);
    await page.mouse.up();
    await expect(menu(page, 'back').locator('[data-hold-jump]')).toHaveText(['5 minutes', '30 minutes', '2 hours', '1 day']);
    await page.waitForTimeout(500);
    expect((await picture(page)).playheadUs).toBe(at);
    await expect(button).toHaveAttribute('aria-expanded', 'true');
    // Esc closes it, gives the focus back to its button and leaves the screen where it was.
    await page.keyboard.press('Escape');
    await expect(menu(page, 'back')).toHaveCount(0);
    await expect(button).toBeFocused();
    expect(await timelineMode(page)).toBe('recorded');
    expect((await picture(page)).playheadUs).toBe(at);
    // A short press is a tap: 30 s back, no menu.
    await expectJump(page, async () => {
      await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await page.mouse.down();
      await page.waitForTimeout(100);
      await page.mouse.up();
    }, (r) => back(r, 30 * S));
    await expect(menu(page, 'back')).toHaveCount(0);
    // Right-click forward: its menu, the same steps forward; "+30 min" is past now, so it goes live.
    await page.locator('[data-jump="forward"]').click({ button: 'right' });
    await expect(menu(page, 'forward').locator('[data-hold-jump]')).toHaveText(['5 minutes', '30 minutes', '2 hours', '1 day']);
    await expectJump(page, () => menu(page, 'forward').locator('[data-hold-jump="30 minutes"]').click(), () => 'live');
    await expect(menu(page, 'forward')).toHaveCount(0);
    // Right-click back while live: "5 minutes" from now, held at the oldest footage.
    await page.locator('[data-jump="back"]').click({ button: 'right' });
    await expect(menu(page, 'back')).toBeVisible();
    await expectJump(page, () => menu(page, 'back').locator('[data-hold-jump="5 minutes"]').click(), (r) => back(r, 5 * MIN), 1.5 * S);
    // A click outside the menu closes it.
    await page.locator('[data-jump="back"]').click({ button: 'right' });
    await expect(menu(page, 'back')).toBeVisible();
    await page.locator('[data-dock-time]').click();
    await expect(menu(page, 'back')).toHaveCount(0);
    await policy('after the hold menu');
  });

  test('the day control and the calendar: same time of day, days before the oldest footage greyed, the next day from live off', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0]);
    const r = await readout(page);
    const today = await page.evaluate(async (now) => {
      const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
      return new Intl.DateTimeFormat('en-CA', { timeZone: info.timezone, year: 'numeric', month: '2-digit', day: '2-digit' }).format(new Date(Math.floor(now / 1000)));
    }, r.serverNowUs);
    // All the fixture's footage is from today: no previous day; live: no next day.
    await expect(page.locator('[data-dock-day]')).toHaveText('Today');
    await expect(page.locator('[data-day-previous]')).toBeDisabled();
    await expect(page.locator('[data-day-next]')).toBeDisabled();
    // The calendar: the last 30 days, Monday first; today is the only day with footage.
    await page.locator('[data-dock-day]').click();
    const calendar = menu(page, 'calendar');
    await expect(calendar).toBeVisible();
    await expect(calendar.getByRole('button', { name: 'Today', exact: true })).toBeDisabled();
    await expect(calendar.locator('.cal-foot')).toHaveText(/^Keeps the time of day\. Oldest recording: Today \d\d:\d\d(:\d\d)?\.$/);
    const days = await calendar.locator('[data-cal-day]').evaluateAll((all) => all.map((b) => ({
      key: b.getAttribute('data-cal-day')!, state: b.getAttribute('data-cal-state')!, disabled: (b as HTMLButtonElement).disabled, current: b.getAttribute('aria-current'),
    })));
    const shown = days.filter((d) => d.state !== 'future');
    expect(shown).toHaveLength(30);
    expect(shown.at(-1)).toEqual({ key: today, state: 'available', disabled: false, current: 'date' });
    for (const day of shown.slice(0, -1)) expect(day).toEqual({ key: day.key, state: 'before-oldest', disabled: true, current: null });
    for (const day of days.filter((d) => d.state === 'future')) expect(day.disabled).toBe(true);
    // The first cell is a Monday: blanks before the window's first day fill the week.
    const blanks = await calendar.locator('.cal-blank').count();
    const firstWeekday = await page.evaluate((key) => (new Date(`${key}T12:00:00Z`).getUTCDay() + 6) % 7, shown[0].key);
    expect(blanks).toBe(firstWeekday);
    // Esc closes it and the focus goes back to the day.
    await page.keyboard.press('Escape');
    await expect(calendar).toHaveCount(0);
    await expect(page.locator('[data-dock-day]')).toBeFocused();
    expect(await timelineMode(page)).toBe('live');
    await page.locator('main[data-screen]').focus();
    // Shift+PgUp: yesterday at this time is before the oldest footage, so the playhead stops there; still today.
    await expectJump(page, () => page.keyboard.press('Shift+PageUp'), (b) => back(b, 24 * 60 * MIN));
    expect((await readout(page)).view.playheadUs - (await readout(page)).earliestUs!).toBeLessThanOrEqual(S);
    await expect(page.locator('[data-dock-day]')).toHaveText('Today');
    await expect(page.locator('[data-day-next]')).toBeEnabled();
    // Picking today in the calendar does nothing: the playhead stays, and play is not interrupted by a seek.
    const at = (await picture(page)).playheadUs;
    await page.locator('[data-dock-day]').click();
    await calendar.locator(`[data-cal-day="${today}"]`).click();
    await expect(calendar).toHaveCount(0);
    await page.waitForTimeout(500);
    expect((await picture(page)).playheadUs).toBe(at);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    await page.locator('[data-dock-day]').click();
    await calendar.locator(`[data-cal-day="${today}"]`).click();
    expect(await screen(page).getAttribute('data-playback')).toBe('playing');
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    // ›: tomorrow at this time is past now: live.
    await expectJump(page, () => page.locator('[data-day-next]').click(), () => 'live');
    await expect(page.locator('[data-day-next]')).toBeDisabled();
    // Shift+PgDn from recorded footage goes live the same way.
    await page.locator('main[data-screen]').focus();
    await expectJump(page, () => page.keyboard.press('r'), (b) => back(b, 30 * S), 1.5 * S);
    await expectJump(page, () => page.keyboard.press('Shift+PageDown'), () => 'live');
    await policy('after the days');
  });

  test('with the panel still down, PgUp is held at the oldest footage the footage mirror gives', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page);
    await page.goto(`${fixture.origin}/camera/${ids[0]}`);
    await drawing(page);
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('PageUp');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
    const at = (await picture(page)).playheadUs;
    // Up comes the panel: the coverage's oldest footage is where the playhead stopped.
    await page.keyboard.press('t');
    await expect.poll(async () => (await readout(page))?.earliestUs ?? null, { timeout: 20_000 }).not.toBeNull();
    const r = await readout(page);
    expect(Math.abs(at - r.earliestUs!)).toBeLessThanOrEqual(S);
    expect(await screen(page).getAttribute('data-playback')).not.toBe('before-oldest');
    await policy('after PgUp with the panel down');
  });

  test('Go live: its button and G leave recorded footage for live; its count is drawn as a badge only when there is one', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    await expect(page.locator('[data-go-live]')).toHaveCount(0);
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    const goLive = page.locator('[data-go-live]');
    await expect(goLive).toBeVisible();
    await expect(goLive).toHaveAttribute('aria-label', 'Go live');
    await expect(goLive).toHaveText('Go live');
    await expect(goLive.locator('[data-go-live-badge]')).toHaveCount(0);
    await expectJump(page, () => goLive.click(), () => 'live');
    await expect(page.locator('[data-edge-chip]')).toBeVisible();
    await page.locator('main[data-screen]').focus();
    await expectJump(page, () => page.keyboard.press('r'), (r) => from(r) - 30 * S, 1.5 * S);
    await expectJump(page, () => page.keyboard.press('g'), () => 'live');
    await policy('after Go live');
  });

  test('the speed: J, K and L and the menu set it; 2× moves the picture about twice as fast as the clock, 0.5× about half', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 70 * S);
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '4');
    await expect(page.locator('[data-speed]')).toHaveText('1×');
    await expectJump(page, () => page.keyboard.press('r'), (r) => from(r) - 30 * S, 1.5 * S);
    await expectJump(page, () => page.keyboard.press('r'), (r) => back(r, 30 * S));
    // L while paused: 2×, and it plays.
    await page.keyboard.press('l');
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '8');
    await expect(page.locator('[data-speed]')).toHaveText('2×');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    /** How far the picture moved over `ms` of the page's clock. */
    const rate = async (ms: number) => {
      const a = await page.evaluate(() => ({ t: performance.now(), us: Number(document.querySelector('[data-camera-screen]')!.getAttribute('data-picture-us')) }));
      await page.waitForTimeout(ms);
      const b = await page.evaluate(() => ({ t: performance.now(), us: Number(document.querySelector('[data-camera-screen]')!.getAttribute('data-picture-us')) }));
      return (b.us - a.us) / ((b.t - a.t) * 1000);
    };
    await page.waitForTimeout(800);
    const fast = await rate(3_000);
    expect(fast).toBeGreaterThan(1.5);
    expect(fast).toBeLessThan(2.5);
    // K: back to 1×, still playing.
    await page.keyboard.press('k');
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '4');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing');
    // The menu: 0.5×.
    await page.locator('[data-speed]').click();
    await expect(menu(page, 'speed').locator('[data-speed-option]')).toHaveText(['0.25×', '0.5×', '1×', '2×', '4×', '8×key pictures', '16×key pictures']);
    await expect(menu(page, 'speed').locator('[aria-checked="true"]')).toHaveText('1×');
    await menu(page, 'speed').locator('[data-speed-option="2"]').click();
    await expect(menu(page, 'speed')).toHaveCount(0);
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '2');
    await page.waitForTimeout(800);
    const slow = await rate(3_000);
    expect(slow).toBeGreaterThan(0.3);
    expect(slow).toBeLessThan(0.75);
    // J: 0.25×; J again holds there.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('j');
    await page.keyboard.press('j');
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '1');
    // A jump keeps playing at the speed chosen: the picture lands about 10 s back and moves on from there.
    const was = await picture(page);
    await page.keyboard.press('ArrowLeft');
    await expect.poll(async () => was.pictureUs - (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(8 * S);
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    const landed = (await picture(page)).pictureUs;
    await expect.poll(async () => (await picture(page)).pictureUs, { timeout: 10_000 }).toBeGreaterThan(landed);
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '1');
    await policy('after the speeds');
  });

  test('Snapshot: the picture on screen as a PNG at the stream’s size, named with the camera and its time, live and recorded', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    const name = fixture.cameras[0].name;
    const size = await mainSize(page, ids[0]);
    const live = await page.evaluate(() => (window as TestWindow).swCameraPicture?.() ?? null);
    const liveSize = live?.stream === 'main' ? size : { width: live!.stats!.width, height: live!.stats!.height };
    // Live, with the button.
    const before = (await readout(page)).serverNowUs;
    const [liveShot] = await Promise.all([page.waitForEvent('download'), page.locator('[data-snapshot]').click()]);
    const after = (await readout(page)).serverNowUs;
    const liveName = liveShot.suggestedFilename();
    expect(liveName.startsWith(`${name} `)).toBe(true);
    expect(liveName).toMatch(/ \d{4}-\d\d-\d\d \d\d-\d\d-\d\d\.png$/);
    const earliestName = `${name} ${(await zoned(page, before - 3 * S)).file}.png`;
    const latestName = `${name} ${(await zoned(page, after + S)).file}.png`;
    expect(liveName >= earliestName && liveName <= latestName, `${liveName} between ${earliestName} and ${latestName}`).toBe(true);
    expect((await downloadLinks(page)).map((l) => [l.href.startsWith('blob:'), l.download])).toEqual([[true, liveName]]);
    const liveBytes = await downloadBytes(liveShot);
    expect(pngSize(liveBytes.head)).toEqual(liveSize);
    expect(liveBytes.length).toBeGreaterThan(1_000);
    await expect(toast(page)).toHaveAttribute('data-dock-toast', 'snapshot');
    await expect(toast(page)).toContainText(`Snapshot saved · ${liveName}`);
    // Recorded, with S: the picture on screen, named with its own time.
    await expectJump(page, () => page.keyboard.press('r'), (r) => from(r) - 30 * S, 1.5 * S);
    const shown = await picture(page);
    const [recordedShot] = await Promise.all([page.waitForEvent('download'), page.keyboard.press('s')]);
    expect(recordedShot.suggestedFilename()).toBe(`${name} ${(await zoned(page, shown.pictureUs)).file}.png`);
    const recordedBytes = await downloadBytes(recordedShot);
    expect(pngSize(recordedBytes.head)).toEqual(size);
    expect(recordedBytes.length).toBeGreaterThan(1_000);
    await expect(toast(page)).toContainText(`Snapshot saved · ${recordedShot.suggestedFilename()}`);
    // The toast's close button; the snapshot left the playhead where it was.
    await page.locator('[data-toast-close]').click();
    await expect(toast(page)).toHaveCount(0);
    expect((await picture(page)).playheadUs).toBe(shown.playheadUs);
    // Nothing of the screen's timers outlives it.
    await page.locator('[data-jump="back"]').focus();
    await page.goto(`${fixture.origin}/`);
    await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraTimelineCounters?.screenTimersAlive ?? 0)).toBe(0);
    await policy('after the snapshots');
  });

  test('the toast: its words go into a live region that is always there, and the focus goes back where it came from when a focused toast button goes', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0]);
    // The live region is there, empty, before any toast; the toast itself is no live region.
    const said = page.locator('[data-toast-said]');
    await expect(said).toHaveAttribute('role', 'status');
    await expect(said).toHaveText('');
    const snapshotButton = page.locator('[data-snapshot]');
    // Snapshot from the keyboard: its button focused, Enter (a click focuses no button in WebKit, as in Safari).
    await snapshotButton.focus();
    const [shot] = await Promise.all([page.waitForEvent('download'), page.keyboard.press('Enter')]);
    await expect(toast(page)).toContainText(`Snapshot saved · ${shot.suggestedFilename()}`);
    await expect(said).toHaveText(`Snapshot saved · ${shot.suggestedFilename()}`);
    expect(await toast(page).getAttribute('role')).toBeNull();
    // Dismissed from the keyboard: the focus goes back to Snapshot, which started it.
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    await expect(snapshotButton).toBeFocused();
    // Gone by itself (6 s) with the focus on its button: the same.
    await Promise.all([page.waitForEvent('download'), page.keyboard.press('Enter')]);
    await expect(toast(page)).toBeVisible();
    await page.locator('[data-toast-close]').focus();
    await expect(toast(page)).toHaveCount(0, { timeout: 10_000 });
    await expect(snapshotButton).toBeFocused();
    // Started by S with no control focused: the focus goes to the screen, which holds the picture.
    await page.locator('main[data-screen]').focus();
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await Promise.all([page.waitForEvent('download'), page.keyboard.press('s')]);
    await expect(toast(page)).toBeVisible();
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    expect(await page.evaluate(() => document.activeElement?.matches('main[data-screen]') ?? false)).toBe(true);
    await policy('after the toasts');
  });

  test('Snapshot clicked with the mouse: its toast, dismissed from the keyboard, gives the focus back to Snapshot', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0]);
    const snapshotButton = page.locator('[data-snapshot]');
    // A click (which focuses no button in WebKit, as in Safari) with the focus on the screen.
    await page.locator('main[data-screen]').focus();
    const [shot] = await Promise.all([page.waitForEvent('download'), snapshotButton.click()]);
    await expect(toast(page)).toContainText(`Snapshot saved · ${shot.suggestedFilename()}`);
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    await expect(snapshotButton).toBeFocused();
    await policy('after the snapshot');
  });

  test('each toast keeps where its focus goes back to: a Save clip started while a Snapshot toast shows does not take it over', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 60 * S, 1440, 409);
    // Save clip's HEAD is answered by the test after 3 s (409 range_gap), so the save is still under way while the
    // Snapshot toast goes, and no clip is saved and no slot is held.
    await page.route('**/v0/cameras/*/export?*', async (route) => {
      await new Promise((resolve) => setTimeout(resolve, 3_000));
      await route.fulfill({ status: 409, headers: { 'X-Error-Code': 'range_gap', 'cache-control': 'no-store' }, body: '' });
    });
    const snapshotButton = page.locator('[data-snapshot]');
    await snapshotButton.focus();
    const [shot] = await Promise.all([page.waitForEvent('download'), page.keyboard.press('Enter')]);
    await expect(toast(page)).toContainText(`Snapshot saved · ${shot.suggestedFilename()}`);
    // Save clip from the keyboard while the Snapshot toast shows.
    await page.locator('[data-save]').focus();
    await page.keyboard.press('Enter');
    await expect(menu(page, 'save')).toBeVisible();
    await menu(page, 'save').locator(`[data-save-length="${30 * S}"]`).focus();
    await page.keyboard.press('Enter');
    await expect(menu(page, 'save')).toHaveCount(0);
    // The Snapshot toast, dismissed while the save waits for its answer: the focus goes back to Snapshot.
    await expect(toast(page)).toContainText('Snapshot saved');
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(snapshotButton).toBeFocused();
    // The save's own toast comes after, and its focus goes back to Save clip, which started it.
    await expect(toast(page).locator('.toast-text')).toHaveText(/^Nothing was recorded in /, { timeout: 10_000 });
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    expect(await page.evaluate(() => document.activeElement?.matches('[data-save], [data-dock-menu="save"] button') ?? false)).toBe(true);
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('after the toasts');
  });

  test('phone landscape: the toast stays while the floating dock fades, and its buttons still work', async ({ browser }) => {
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 844, height: 390 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);
      await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 1_000; });
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      await drawing(page);
      await expect(screen(page)).toHaveAttribute('data-layout', 'floating');
      if ((await screen(page).getAttribute('data-dock-shown')) !== 'shown') await page.touchscreen.tap(420, 80);
      await expect(screen(page)).toHaveAttribute('data-dock-shown', 'shown');
      await Promise.all([page.waitForEvent('download'), page.locator('[data-snapshot]').tap()]);
      await expect(toast(page)).toBeVisible();
      // Above the shown dock.
      const dockBox = (await page.locator('[data-dock]').boundingBox())!;
      expect((await toast(page).boundingBox())!.y + (await toast(page).boundingBox())!.height).toBeLessThanOrEqual(dockBox.y + 0.5);
      // The dock fades with the overlay; the toast does not.
      await expect(screen(page)).toHaveAttribute('data-dock-shown', 'hidden');
      await page.waitForTimeout(600);
      const seen = await toast(page).evaluate((e) => {
        let opacity = 1;
        for (let n: Element | null = e; n; n = n.parentElement) opacity *= Number(getComputedStyle(n).opacity);
        const close = e.querySelector('[data-toast-close]')!;
        return { opacity, pointerEvents: getComputedStyle(close).pointerEvents };
      });
      expect(seen).toEqual({ opacity: 1, pointerEvents: 'auto' });
      // Inside the window, and its close button takes a tap.
      const box = (await toast(page).boundingBox())!;
      expect(box.y).toBeGreaterThanOrEqual(0);
      expect(box.y + box.height).toBeLessThanOrEqual(390);
      await page.locator('[data-toast-close]').tap();
      await expect(toast(page)).toHaveCount(0);
      await policy('after the floating toast');
    } finally {
      await context.close();
    }
  });

  test('catching up: play at 1× from just behind now turns live with "Caught up · live"; at 0.5× from the same place it never does', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 40 * S);
    // Space while live pauses a little behind now; Space again plays at 1×, close enough to follow into live.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live', { timeout: 15_000 });
    await expect(toast(page)).toHaveAttribute('data-dock-toast', 'caught-up');
    await expect(toast(page)).toContainText('Caught up · live');
    // The same at 0.5× (J from paused plays at 0.5×): it falls behind and stays on recorded footage.
    await page.keyboard.press(' ');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 10_000 });
    await page.keyboard.press('j');
    await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '2');
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 10_000 });
    for (let i = 0; i < 8; i++) {
      await page.waitForTimeout(1_000);
      expect(await timelineMode(page)).toBe('recorded');
      expect(await screen(page).getAttribute('data-playback')).toBe('playing');
    }
    await policy('after catching up');
  });

  test('a snapshot asked for while a jump is on its way never replaces the jump: S right after ← while paused, and the jump still lands', async ({ context, page }) => {
    const policy = await open(context, page, ids[0], 60 * S);
    const downloads: Download[] = [];
    page.on('download', (d) => downloads.push(d));
    await expectJump(page, () => page.keyboard.press('r'), (r) => from(r) - 30 * S, 1.5 * S);
    const want = back(await readout(page), 10 * S);
    expect((await picture(page)).playheadUs - want).toBeGreaterThan(9 * S);
    // ← then S at once: the worker has the seek before the snapshot, and the target is not painted yet.
    await page.keyboard.press('ArrowLeft');
    await page.keyboard.press('s');
    await expect.poll(async () => Math.abs((await picture(page)).pictureUs - want), { timeout: 10_000 }).toBeLessThanOrEqual(S);
    // It stays there: nothing seeks back to the picture that was on screen when S was pressed.
    await page.waitForTimeout(4_000);
    const after = await picture(page);
    expect(Math.abs(after.pictureUs - want)).toBeLessThanOrEqual(S);
    expect(Math.abs(after.playheadUs - want)).toBeLessThanOrEqual(S);
    // The snapshot answered (the old picture was let go, so with no picture), and saved nothing it should not have.
    await expect(toast(page)).toHaveAttribute('data-dock-toast', /^snapshot(-failed)?$/);
    if ((await toast(page).getAttribute('data-dock-toast')) === 'snapshot-failed') expect(downloads).toHaveLength(0);
    await policy('after a snapshot during a jump');
  });

  test('an export HEAD that answers 200 keeps the slot for its GET: another export by the same device is refused in between, the GET is not', async ({ context, page }) => {
    // The refused export is the browser's console line for a 429, which this test asks for.
    const policy = await open(context, page, ids[0], 40 * S, 1440, 429);
    const answers = await page.evaluate(async (camera) => {
      const now = Date.now() * 1000;
      const at = (start: number) => `/v0/cameras/${camera}/export?stream=main&start_us=${start}&end_us=${start + 10 * 1_000_000}`;
      const a = at(now - 30 * 1_000_000), b = at(now - 25 * 1_000_000);
      const head = await fetch(a, { method: 'HEAD', cache: 'no-store' });
      // Another export by this device between the HEAD and its GET (a second tab).
      const other = await fetch(b, { cache: 'no-store' });
      const otherCode = other.headers.get('content-type')?.includes('json') ? ((await other.json()) as { code: string }).code : '';
      if (other.ok) await other.body?.cancel();
      // The same HEAD again: only the GET takes the reservation, so it is refused, and the GET still has it.
      const again = await fetch(a, { method: 'HEAD', cache: 'no-store' });
      // The GET the HEAD announced.
      const get = await fetch(a, { cache: 'no-store' });
      const bytes = (await get.arrayBuffer()).byteLength;
      return {
        head: head.status, other: other.status, otherCode, again: again.status, againCode: again.headers.get('x-error-code'),
        get: get.status, bytes, length: Number(head.headers.get('content-length')),
      };
    }, ids[0]);
    expect(answers).toEqual({
      head: 200, other: 429, otherCode: 'rate_limited', again: 429, againCode: 'rate_limited', get: 200, bytes: answers.length, length: answers.length,
    });
    expect(answers.length).toBeGreaterThan(0);
    await policy('after the reservation');
  });

  test('Save clip again on the same paused clip within 10 s, its first download never asked for: the toast says to try again in a few seconds', async ({ context, page, browserName }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 60 * S, 1440, 429);
    // The browser's GET of the first clip is never made (a download the person's browser did not start): the page's
    // download link is recorded but not clicked, so the first HEAD's reservation stands for 10 s.
    const holdDownloads = (hold: boolean) => page.evaluate((on) => { (window as Window & { __holdDownloads?: boolean }).__holdDownloads = on; }, hold);
    await page.evaluate(() => {
      const click = HTMLAnchorElement.prototype.click;
      HTMLAnchorElement.prototype.click = function (this: HTMLAnchorElement) {
        if ((window as Window & { __holdDownloads?: boolean }).__holdDownloads && this.hasAttribute('download')) return;
        return click.call(this);
      };
    });
    await holdDownloads(true);
    await expectJump(page, () => page.keyboard.press('r'), (r) => from(r) - 30 * S, 1.5 * S);
    await page.locator('main[data-screen]').focus();
    if ((await picture(page)).kind !== 'paused') await page.keyboard.press(' ');
    await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toBe('paused');
    const save = async () => {
      await page.locator('[data-save]').click();
      await menu(page, 'save').locator(`[data-save-length="${30 * S}"]`).click();
    };
    await save();
    await expect(toast(page)).toHaveAttribute('data-dock-toast', /^saving/);
    await save();
    await expect(toast(page).locator('.toast-text')).toHaveText('The last clip was asked for moments ago. Try again in a few seconds, or when its download has finished.');
    // After the 10 s the same clip is asked for again without a refusal, and this time its download is let through.
    await page.waitForTimeout(10_500);
    await holdDownloads(false);
    await save();
    await expect(toast(page)).toHaveAttribute('data-dock-toast', /^saving/);
    // WebKit starts no download here (see the note at the top): its reservation is left to lapse, as no later test
    // on this server and device may find it.
    if (browserName === 'webkit') await page.waitForTimeout(10_500);
    await policy('after the second save');
  });

  test('a refused Save clip is read from its HEAD alone: the code from X-Error-Code, a format change’s part from X-Format-Change-Us', async ({ context, page }) => {
    test.setTimeout(150_000);
    // The fixture's cameras never change format, so the test answers the page's HEAD itself, as the server would.
    const policy = await open(context, page, ids[0], 60 * S, 1440, 409);
    let answer: Record<string, string> = {};
    const asked: string[] = [];
    await page.route('**/v0/cameras/*/export?*', async (route) => {
      asked.push(route.request().method());
      if (route.request().method() !== 'HEAD') return route.continue();
      const url = new URL(route.request().url());
      const change = (Number(url.searchParams.get('start_us')) + Number(url.searchParams.get('end_us'))) / 2;
      const headers: Record<string, string> = { 'cache-control': 'no-store', ...answer };
      if (headers['X-Format-Change-Us'] === 'middle') headers['X-Format-Change-Us'] = String(change);
      await route.fulfill({ status: 409, headers, body: '' });
    });
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    for (const [headers, words] of [
      [{ 'X-Error-Code': 'range_gap' }, /^Nothing was recorded in /],
      [{ 'X-Error-Code': 'format_change', 'X-Format-Change-Us': 'middle' }, /^This clip crosses a change in the camera’s video format, so it cannot be saved as one file\. Save the part before it, .+\?$/],
    ] as const) {
      answer = headers;
      asked.length = 0;
      await page.locator('[data-save]').click();
      await menu(page, 'save').locator(`[data-save-length="${30 * S}"]`).click();
      await expect(toast(page).locator('.toast-text')).toHaveText(words);
      // Nothing but the one HEAD: no GET to learn the code, no more HEADs to find the part.
      await page.waitForTimeout(500);
      expect(asked).toEqual(['HEAD']);
      expect(await downloadLinks(page)).toEqual([]);
    }
    await expect(page.locator('[data-toast-action]')).toHaveText('Save that part');
    await page.locator('[data-toast-close]').click();
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('after the refusals');
  });

  test('Save clip: around the playhead, its request has the range and gaps=skip; the download is the clip and the toast says what was left out', async ({ context, page, browserName }) => {
    /** Clicks `what`, and gives the download in Chrome; in WebKit none starts (see the note at the top). */
    const saving = async (what: () => Promise<void>) => {
      if (browserName === 'webkit') { await what(); return null; }
      const [download] = await Promise.all([page.waitForEvent('download'), what()]);
      return download;
    };
    test.setTimeout(150_000);
    const exports: Request[] = [];
    page.on('request', (request) => { if (request.url().includes('/export?')) exports.push(request); });
    const policy = await open(context, page, ids[1]);
    const name = fixture.cameras[1].name;
    const advertised = await page.evaluate(async () => ((await (await fetch('/v0/info')).json()) as { capabilities: string[] }).capabilities.includes('export.skip_gaps'));
    expect(advertised).toBe(true);
    // Into the gap: the clip around it has the gap inside.
    const middle = Math.round((gap.fromUs + gap.toUs) / 2);
    await dragTo(page, middle);
    await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
    const playhead = (await picture(page)).playheadUs;
    // The menu: its head says the time; the lengths.
    await page.locator('[data-save]').click();
    const saves = menu(page, 'save');
    await expect(saves.locator('.menu-head')).toHaveText(`Save around ${(await zoned(page, playhead)).time}`);
    await expect(saves.locator('[data-save-length]')).toHaveText(['30 s', '2 min', '10 min']);
    for (const item of await saves.locator('[data-save-length]').all()) await expect(item).toBeEnabled();
    const head = page.waitForResponse((response) => response.request().method() === 'HEAD' && response.url().includes('/export?'));
    const download = await saving(() => saves.locator(`[data-save-length="${30 * S}"]`).click());
    const checked = await head;
    // The HEAD asked first, then the page handed the browser a link to the same export to save (a download is not
    // one of the page's requests, so the link and the download's own address are the check).
    expect(exports.map((r) => r.method()).filter((m) => m !== 'GET')).toEqual(['HEAD']);
    await expect.poll(async () => (await downloadLinks(page)).length).toBe(1);
    const [link] = await downloadLinks(page);
    expect(link.href).toBe(exports[0].url());
    if (download) expect(download.url()).toBe(exports[0].url());
    const url = new URL(exports[0].url());
    expect(url.pathname).toBe(`/v0/cameras/${ids[1]}/export`);
    const query = Object.fromEntries(url.searchParams);
    expect(Object.keys(query).sort()).toEqual(['end_us', 'gaps', 'start_us', 'stream']);
    expect(query.stream).toBe('main');
    expect(query.gaps).toBe('skip');
    const [start, end] = [Number(query.start_us), Number(query.end_us)];
    expect(end - start).toBe(30 * S);
    expect(Math.abs((start + end) / 2 - playhead)).toBeLessThanOrEqual(1);
    expect(start).toBeLessThan(gap.fromUs);
    expect(end).toBeGreaterThan(gap.toUs);
    // The answer: X-Gaps with the gap, the exported range.
    const headers = checked.headers();
    expect(checked.status()).toBe(200);
    expect(headers['x-gaps']).toMatch(/^\d+-\d+(,\d+-\d+)*$/);
    // The download: its name from the exported start, the clip's bytes ('ftyp' first), all of Content-Length.
    const fileName = `${name} ${(await zoned(page, Number(headers['x-start-us']))).file}.mp4`;
    expect(link.download).toBe(fileName);
    if (download) {
      expect(download.suggestedFilename()).toBe(fileName);
      const bytes = await downloadBytes(download);
      expect(bytes.head.subarray(4, 8).toString('latin1')).toBe('ftyp');
      expect(bytes.length).toBe(Number(headers['content-length']));
    }
    // The toast: what is being saved and how much was left out.
    await expect(toast(page)).toHaveAttribute('data-dock-toast', 'saving-gaps');
    const span = `${(await zoned(page, Number(headers['x-start-us']))).time}–${(await zoned(page, Number(headers['x-end-us']))).time}`;
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(`^Saving ${name} ${span} · MP4 · (\\d+ minutes? )?\\d+ seconds? with no recording left out$`));
    expect(await timelineMode(page)).toBe('recorded');
    // E opens the menu from the keyboard, with the focus in it; Esc closes it.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('e');
    await expect(saves).toBeVisible();
    await expect(saves.locator('[data-save-length]').first()).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(saves).toHaveCount(0);
    await expect(page.locator('[data-save]')).toBeFocused();
    // From live: the 30 s up to now. In WebKit no download GET was sent (see the note at the top), so the first
    // clip's HEAD still holds its 10 s reservation and a second clip would be refused until it lapses.
    await page.locator('[data-toast-close]').click();
    if (browserName === 'webkit') await page.waitForTimeout(10_500);
    await expectJump(page, () => page.keyboard.press('g'), () => 'live');
    exports.length = 0;
    const now = (await readout(page)).serverNowUs;
    await page.locator('[data-save]').click();
    const fromLive = await saving(() => saves.locator(`[data-save-length="${30 * S}"]`).click());
    await expect.poll(async () => (await downloadLinks(page)).length).toBe(2);
    const liveLink = (await downloadLinks(page))[1];
    expect(liveLink.href).toBe(exports.find((r) => r.method() === 'HEAD')!.url());
    const live = Object.fromEntries(new URL(liveLink.href).searchParams);
    expect(Number(live.end_us) - Number(live.start_us)).toBe(30 * S);
    expect(Math.abs(Number(live.end_us) - now)).toBeLessThan(3 * S);
    if (fromLive) expect((await downloadBytes(fromLive)).head.subarray(4, 8).toString('latin1')).toBe('ftyp');
    await expect(toast(page)).toHaveAttribute('data-dock-toast', /^saving(-gaps)?$/);
    expect(await timelineMode(page)).toBe('live');
    await policy('after saving clips');
  });

  test('an open menu takes the keys: none reaches the camera’s shortcuts, from inside it or not, and Esc gives the focus back to its control', async ({ context, page }) => {
    test.setTimeout(150_000);
    const policy = await open(context, page, ids[0], 60 * S);
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    const speedButton = page.locator('[data-speed]');
    /** The screen as the camera's shortcuts would change it: its camera, the panel, live or recorded. */
    const state = async () => ({ url: page.url(), panel: await screen(page).getAttribute('data-panel'), mode: await timelineMode(page) });
    const before = await state();
    expect(before).toMatchObject({ panel: 'up', mode: 'recorded' });
    // Focus in the speed menu: G, T, a digit, `,` and `.` do nothing to the screen, and the menu stays open.
    await speedButton.click();
    await expect(menu(page, 'speed')).toBeVisible();
    await expect(menu(page, 'speed').locator('[aria-checked="true"]')).toBeFocused();
    for (const key of ['g', 't', '2', ',', '.', 'k']) {
      await page.keyboard.press(key);
      await page.waitForTimeout(150);
      expect(await state(), `${key} with the focus in the menu`).toEqual(before);
      await expect(menu(page, 'speed'), `${key} with the focus in the menu`).toBeVisible();
    }
    await page.keyboard.press('Escape');
    await expect(menu(page, 'speed')).toHaveCount(0);
    await expect(speedButton).toBeFocused();
    expect(await state()).toEqual(before);
    // The focus moved out of an open menu (to the screen) comes back to it: the keys are still the menu's, and Esc
    // closes it and gives the focus to its control, the panel staying up.
    await page.locator('[data-jump="back"]').click({ button: 'right' });
    await expect(menu(page, 'back')).toBeVisible();
    await page.locator('main[data-screen]').focus();
    expect(await page.evaluate(() => document.activeElement?.closest('[data-dock-menu="back"]') != null)).toBe(true);
    const at = (await picture(page)).playheadUs;
    for (const key of ['g', 't', '2', 'r', 'ArrowLeft']) {
      await page.keyboard.press(key);
      await page.waitForTimeout(150);
      expect(await state(), `${key} after the focus was moved out of the menu`).toEqual(before);
      await expect(menu(page, 'back'), `${key} after the focus was moved out of the menu`).toBeVisible();
    }
    expect((await picture(page)).playheadUs).toBe(at);
    await page.keyboard.press('Escape');
    await expect(menu(page, 'back')).toHaveCount(0);
    await expect(page.locator('[data-jump="back"]')).toBeFocused();
    expect(await state()).toEqual(before);
    await policy('after the menu keys');
  });

  test('an open menu keeps the focus: Tab and Shift+Tab go round its buttons, a focus moved outside comes back, and Enter acts in it, never on Play behind it', async ({ context, page }) => {
    test.setTimeout(180_000);
    const policy = await open(context, page, ids[0], 60 * S, 1440, 409);
    // Save clip's Enter is answered by the test (409 range_gap), so no clip is saved and no slot is held.
    await page.route('**/v0/cameras/*/export?*', (route) => route.fulfill({ status: 409, headers: { 'X-Error-Code': 'range_gap', 'cache-control': 'no-store' }, body: '' }));
    await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
    const play = page.locator('[data-camera-dock] .play');
    await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toMatch(/^(playing|paused)$/);
    if ((await picture(page)).kind === 'paused') await play.click();
    await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toBe('playing');
    const inMenu = (name: string) => page.evaluate((n) => document.activeElement?.closest(`[data-dock-menu="${n}"]`) != null, name);
    const openers = {
      speed: () => page.locator('[data-speed]').click(),
      back: () => page.locator('[data-jump="back"]').click({ button: 'right' }),
      forward: () => page.locator('[data-jump="forward"]').click({ button: 'right' }),
      calendar: () => page.locator('[data-dock-day]').click(),
      save: () => page.locator('[data-save]').click(),
    };
    for (const [name, openIt] of Object.entries(openers)) {
      await openIt();
      await expect(menu(page, name)).toBeVisible();
      expect(await inMenu(name), `${name} opened`).toBe(true);
      const count = await menu(page, name).locator('button:not(:disabled)').count();
      const first = await page.evaluate(() => document.activeElement?.outerHTML);
      for (const key of ['Tab', 'Shift+Tab']) {
        for (let i = 0; i < count; i++) {
          await page.keyboard.press(key);
          expect(await inMenu(name), `${key} ${i + 1} of ${count} in ${name}`).toBe(true);
        }
        // Round once: back where it began.
        expect(await page.evaluate(() => document.activeElement?.outerHTML), `${key} round ${name}`).toBe(first);
      }
      // Play focused by a script: the focus comes back to the menu, so Enter acts in it, never on Play.
      await play.focus();
      expect(await inMenu(name), `${name} after Play was focused`).toBe(true);
      await menu(page, name).locator('button:not(:disabled)').first().focus();
      const before = await readout(page);
      await page.keyboard.press('Enter');
      await expect(menu(page, name)).toHaveCount(0);
      if (name === 'speed') {
        // The first speed is 0.25×: chosen in the menu, playing goes on (Play would have paused it).
        await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '1');
        expect((await picture(page)).kind).toMatch(/^(playing|seeking)$/);
        await page.keyboard.press('l');
        await page.keyboard.press('l');
        await expect(page.locator('[data-speed]')).toHaveAttribute('data-speed', '4');
      } else if (name === 'back' || name === 'forward') {
        // Its first step: a jump of 5 min (back, held at the oldest footage; forward, past now, goes live).
        if (name === 'back') await expect.poll(async () => Math.abs((await picture(page)).playheadUs - back(before, 5 * MIN)), { timeout: 10_000 }).toBeLessThanOrEqual(1.5 * S);
        else await expect.poll(() => timelineMode(page), { timeout: 10_000 }).toBe('live');
        if (name === 'forward') await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
      } else if (name === 'calendar') {
        // Its first enabled day is today, the day shown: nothing changes.
        expect((await picture(page)).kind).toMatch(/^(playing|seeking)$/);
      } else {
        // The first length: the save is asked for (here refused), and playing goes on.
        await expect(toast(page).locator('.toast-text')).toHaveText(/^Nothing was recorded in /);
        expect((await picture(page)).kind).toMatch(/^(playing|seeking)$/);
      }
      await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toMatch(/^(playing|paused)$/);
      if ((await picture(page)).kind === 'paused') await play.click();
      await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toBe('playing');
    }
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('after the menus');
  });

  test('E with the panel down opens Save in the bar over the picture, its first length focused, and leaves the panel down', async ({ context, page }) => {
    const policy = await open(context, page, ids[0]);
    await page.keyboard.press('t');
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await page.keyboard.press('e');
    await expect(menu(page, 'save')).toBeVisible();
    await expect(page.locator('[data-play-bar="shown"] [data-dock-menu="save"]')).toHaveCount(1);
    await expect(menu(page, 'save').locator('[data-save-length]:not(:disabled)').first()).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(menu(page, 'save')).toHaveCount(0);
    await expect(page.locator('[data-play-bar] [data-save]')).toBeFocused();
    await expect(screen(page)).toHaveAttribute('data-panel', 'down');
    await policy('after E');
  });

  for (const viewport of [{ width: 390, height: 844 }, { width: 320, height: 640 }, { width: 844, height: 390 }]) {
    test(`on a ${viewport.width}×${viewport.height} touch screen the calendar, the speed and the Save clip menus stay inside the window`, async ({ browser }) => {
      test.setTimeout(150_000);
      const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport });
      try {
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([admin]);
        const page = await context.newPage();
        const policy = await watch(page);
        // A floating dock (phone landscape) stays up for the whole test.
        await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 600_000; });
        await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
        await drawing(page);
        if ((await screen(page).getAttribute('data-panel')) !== 'up') await page.touchscreen.tap(viewport.width / 2, 80);
        await expect(screen(page)).toHaveAttribute('data-panel', 'up');
        await covered(page);
        await page.locator('[data-jump="back"]').tap();
        await expect.poll(() => timelineMode(page), { timeout: 10_000 }).toBe('recorded');
        // On a phone the speed is in ⋯, held either way.
        for (const [name, opener] of [['calendar', '[data-dock-day]'], ['speed', '[data-more]'], ['save', '[data-save]']] as const) {
          await page.locator(opener).tap();
          if (name === 'speed') await page.locator('[data-more-speed]').tap();
          await expect(menu(page, name)).toBeVisible();
          await page.waitForTimeout(100);
          const box = (await menu(page, name).boundingBox())!;
          expect(box.x, `${name} left`).toBeGreaterThanOrEqual(0);
          expect(box.y, `${name} top`).toBeGreaterThanOrEqual(0);
          expect(box.x + box.width, `${name} right`).toBeLessThanOrEqual(viewport.width + 0.5);
          expect(box.y + box.height, `${name} bottom`).toBeLessThanOrEqual(viewport.height + 0.5);
          // Whatever is cut off by the cap scrolls: the last button can be brought into view.
          const last = menu(page, name).locator('button').last();
          await last.scrollIntoViewIfNeeded();
          const lastBox = (await last.boundingBox())!;
          expect(lastBox.y, `${name}'s last button`).toBeGreaterThanOrEqual(box.y - 0.5);
          expect(lastBox.y + lastBox.height, `${name}'s last button`).toBeLessThanOrEqual(box.y + box.height + 0.5);
          await page.locator(opener).tap();
          await expect(menu(page, name)).toHaveCount(0);
        }
        await policy(`menus at ${viewport.width}×${viewport.height}`);
      } finally {
        await context.close();
      }
    });
  }

  test('on an 844×390 touch screen the calendar keeps its focused date in view, on opening and at each Tab, scrolling only itself', async ({ browser }) => {
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 844, height: 390 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);
      await page.addInitScript(() => { (window as Window & { swTestOverlayIdleMs?: number }).swTestOverlayIdleMs = 600_000; });
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      await drawing(page);
      if ((await screen(page).getAttribute('data-panel')) !== 'up') await page.touchscreen.tap(422, 80);
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await covered(page);
      // The focused control against the menu's visible area (inside its border), and every scroll outside the menu.
      const inView = () => page.evaluate(() => {
        const menuElement = document.querySelector<HTMLElement>('[data-dock-menu="calendar"]')!;
        const focused = document.activeElement as HTMLElement;
        const m = menuElement.getBoundingClientRect();
        const f = focused.getBoundingClientRect();
        const top = m.top + menuElement.clientTop;
        const left = m.left + menuElement.clientLeft;
        const outside: number[] = [window.scrollX, window.scrollY];
        for (let e = menuElement.parentElement; e; e = e.parentElement) outside.push(e.scrollTop, e.scrollLeft);
        return {
          inMenu: menuElement.contains(focused) && focused !== menuElement,
          inside: f.top >= top - 0.5 && f.bottom <= top + menuElement.clientHeight + 0.5 && f.left >= left - 0.5 && f.right <= left + menuElement.clientWidth + 0.5,
          scrolledOutside: outside.some((v) => v !== 0),
          label: focused.getAttribute('aria-label') ?? focused.textContent?.trim() ?? '',
        };
      });
      await page.locator('[data-dock-day]').tap();
      await expect(menu(page, 'calendar')).toBeVisible();
      await page.waitForTimeout(100);
      const opened = await inView();
      expect(opened, 'on opening').toMatchObject({ inMenu: true, inside: true, scrolledOutside: false });
      for (const key of ['Tab', 'Tab', 'Shift+Tab', 'Shift+Tab', 'Shift+Tab']) {
        await page.keyboard.press(key);
        expect(await inView(), `after ${key}`).toMatchObject({ inMenu: true, inside: true, scrolledOutside: false });
      }
      await policy('after the calendar');
    } finally {
      await context.close();
    }
  });

  test('a finger pressed on a 30 s button and moved off it does nothing: no jump, no hold menu', async ({ browser, browserName }) => {
    test.skip(browserName !== 'chromium', 'raw touch points are sent through Chrome’s DevTools protocol, which WebKit does not have');
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 844 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      await drawing(page);
      await covered(page);
      const cdp = await context.newCDPSession(page);
      const touch = (type: 'touchStart' | 'touchMove' | 'touchEnd', x?: number, y?: number) =>
        cdp.send('Input.dispatchTouchEvent', { type, touchPoints: x === undefined ? [] : [{ x, y: y!, id: 1 }] });
      const box = (await page.locator('[data-jump="back"]').boundingBox())!;
      const y = box.y + box.height / 2;
      // Pressed 3 px inside its left edge and moved 8 px past it: less than the move that starts a pan (which ends the
      // press with pointercancel), so the press is still the button's, captured by it. Left, because Chrome's own
      // tap clicks whatever is under the finger when it lifts, and the play button is to the right.
      const inside = box.x + 3;
      const outside = box.x - 8;
      expect(await page.evaluate(([x, y]) => document.elementFromPoint(x, y)?.closest('button, a, input') ?? null, [outside, y])).toBeNull();
      // Held there past the hold time (420 ms): no hold menu, and letting go jumps nowhere.
      await touch('touchStart', inside, y);
      await page.waitForTimeout(60);
      await touch('touchMove', outside, y);
      await page.waitForTimeout(700);
      await touch('touchEnd');
      await page.waitForTimeout(500);
      await expect(menu(page, 'back')).toHaveCount(0);
      expect(await timelineMode(page)).toBe('live');
      // Let go off the button before the hold time: no jump.
      await touch('touchStart', inside, y);
      await page.waitForTimeout(60);
      await touch('touchMove', outside, y);
      await page.waitForTimeout(60);
      await touch('touchEnd');
      await page.waitForTimeout(700);
      expect(await timelineMode(page)).toBe('live');
      // Moved off and back on before letting go: still nothing (the press ended when it left).
      await touch('touchStart', inside, y);
      await page.waitForTimeout(60);
      await touch('touchMove', outside, y);
      await page.waitForTimeout(60);
      await touch('touchMove', inside, y);
      await page.waitForTimeout(60);
      await touch('touchEnd');
      await page.waitForTimeout(700);
      await expect(menu(page, 'back')).toHaveCount(0);
      expect(await timelineMode(page)).toBe('live');
      // A tap that stays on the button still jumps.
      await touch('touchStart', inside, y);
      await page.waitForTimeout(80);
      await touch('touchEnd');
      await expect.poll(() => timelineMode(page), { timeout: 10_000 }).toBe('recorded');
      await expect(menu(page, 'back')).toHaveCount(0);
      await policy('after the touches');
    } finally {
      await context.close();
    }
  });

  test('a second finger on the other 30 s button neither takes the press over nor leaves the first finger’s hold armed', async ({ browser, browserName }) => {
    test.skip(browserName !== 'chromium', 'raw touch points are sent through Chrome’s DevTools protocol, which WebKit does not have');
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 844 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      await drawing(page);
      await covered(page);
      const cdp = await context.newCDPSession(page);
      type Point = { x: number; y: number; id: number };
      const touch = (type: 'touchStart' | 'touchMove' | 'touchEnd', points: Point[]) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: points });
      const backBox = (await page.locator('[data-jump="back"]').boundingBox())!;
      const forwardButton = page.locator('[data-jump="forward"]');
      const y = backBox.y + backBox.height / 2;
      // A tap on 30 s back leaves live, so 30 s forward can be pressed.
      await touch('touchStart', [{ x: backBox.x + backBox.width / 2, y, id: 1 }]);
      await page.waitForTimeout(80);
      await touch('touchEnd', []);
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded', { timeout: 10_000 });
      await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
      await expect(forwardButton).toBeEnabled();
      const fwd = (await forwardButton.boundingBox())!;
      const before = (await picture(page)).playheadUs;
      // The first finger presses 30 s back (3 px inside its left edge, as above); a second taps 30 s forward while
      // it is down; then the first moves off its button and stays down past the hold time (420 ms).
      const first = { x: backBox.x + 3, y, id: 1 };
      const second = { x: fwd.x + fwd.width / 2, y: fwd.y + fwd.height / 2, id: 2 };
      await touch('touchStart', [first]);
      await page.waitForTimeout(60);
      await touch('touchStart', [first, second]);
      await page.waitForTimeout(60);
      // Chrome lifts the points a touchEnd names.
      await touch('touchEnd', [second]);
      await page.waitForTimeout(60);
      await touch('touchMove', [{ ...first, x: backBox.x - 8 }]);
      await page.waitForTimeout(700);
      await touch('touchEnd', []);
      await page.waitForTimeout(500);
      // The press stayed the first finger's: moving off its button ended it, so no hold menu opened, and the second
      // finger's tap jumped nowhere.
      await expect(menu(page, 'back')).toHaveCount(0);
      await expect(menu(page, 'forward')).toHaveCount(0);
      expect(await timelineMode(page)).toBe('recorded');
      expect((await picture(page)).playheadUs).toBe(before);
      // Both buttons still answer a single finger afterwards.
      await touch('touchStart', [second]);
      await page.waitForTimeout(80);
      await touch('touchEnd', []);
      await expect.poll(async () => (await picture(page)).playheadUs, { timeout: 10_000 }).not.toBe(before);
      await policy('after the touches');
    } finally {
      await context.close();
    }
  });

  test('a right-click on 30 s forward while a finger holds 30 s back opens nothing, and the back hold menu opens on its own delay', async ({ browser, browserName }) => {
    test.skip(browserName !== 'chromium', 'raw touch points are sent through Chrome’s DevTools protocol, which WebKit does not have');
    test.setTimeout(150_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 844 } });
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      const page = await context.newPage();
      const policy = await watch(page);
      await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
      await drawing(page);
      await covered(page);
      const cdp = await context.newCDPSession(page);
      type Point = { x: number; y: number; id: number };
      const touch = (type: 'touchStart' | 'touchEnd', points: Point[]) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: points });
      const backBox = (await page.locator('[data-jump="back"]').boundingBox())!;
      const forwardButton = page.locator('[data-jump="forward"]');
      const finger = { x: backBox.x + backBox.width / 2, y: backBox.y + backBox.height / 2, id: 1 };
      // A tap on 30 s back leaves live, so 30 s forward can be pressed.
      await touch('touchStart', [finger]);
      await page.waitForTimeout(80);
      await touch('touchEnd', []);
      await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded', { timeout: 10_000 });
      await expect(screen(page)).toHaveAttribute('data-playback', /^(paused|gap)$/, { timeout: 15_000 });
      await expect(forwardButton).toBeEnabled();
      const fwd = (await forwardButton.boundingBox())!;
      const before = (await picture(page)).playheadUs;
      // The finger holds 30 s back; the mouse right-clicks 30 s forward at once.
      await touch('touchStart', [finger]);
      const pressedAt = Date.now();
      await page.mouse.click(fwd.x + fwd.width / 2, fwd.y + fwd.height / 2, { button: 'right' });
      expect(Date.now() - pressedAt, 'the right-click came before the hold time').toBeLessThan(400);
      await page.waitForTimeout(100);
      // Read once, not waited for: the back hold's menu would replace an opened forward menu within the hold time.
      expect(await page.evaluate(() => [...document.querySelectorAll('[data-dock-menu]')].map((m) => m.getAttribute('data-dock-menu'))), 'menus open after the right-click').toEqual([]);
      // The back hold still runs: its menu opens on its own delay (420 ms), with the finger still down.
      await expect(menu(page, 'back')).toBeVisible({ timeout: 2_000 });
      await expect(menu(page, 'forward')).toHaveCount(0);
      await touch('touchEnd', []);
      await page.waitForTimeout(300);
      await expect(menu(page, 'back')).toBeVisible();
      expect((await picture(page)).playheadUs).toBe(before);
      await page.keyboard.press('Escape');
      await expect(menu(page, 'back')).toHaveCount(0);
      await policy('after the presses');
    } finally {
      await context.close();
    }
  });

  for (const viewport of [{ width: 320, height: 640 }, { width: 390, height: 660 }]) {
    test(`on a ${viewport.width}×${viewport.height} touch screen every dock button has its own 44 px target, live and paused`, async ({ browser }) => {
      test.setTimeout(150_000);
      const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport });
      try {
        await useLoopbackApp(context, fixture.origin);
        await context.addCookies([admin]);
        const page = await context.newPage();
        const policy = await watch(page);
        await page.goto(`${fixture.origin}/camera/${ids[0]}?panel=1`);
        await drawing(page);
        await covered(page);
        const check = async (when: string) => {
          const buttons = await page.evaluate(() => [...document.querySelectorAll<HTMLElement>('[data-camera-dock] button')]
            .map((b) => ({ name: b.getAttribute('aria-label') || b.textContent?.trim() || b.className, r: b.getBoundingClientRect() }))
            .filter((b) => b.r.width > 0 && b.r.height > 0)
            .map((b) => ({ name: b.name, x: b.r.x, y: b.r.y, right: b.r.right, bottom: b.r.bottom, w: b.r.width, h: b.r.height })));
          expect(buttons.length, when).toBeGreaterThan(5);
          for (const b of buttons) {
            expect({ name: b.name, w: b.w >= 44 - 0.5, h: b.h >= 44 - 0.5 }, `${b.name} ${when}`).toEqual({ name: b.name, w: true, h: true });
            expect(b.x, `${b.name} ${when}`).toBeGreaterThanOrEqual(-0.5);
            expect(b.right, `${b.name} ${when}`).toBeLessThanOrEqual(viewport.width + 0.5);
          }
          for (let i = 0; i < buttons.length; i++) {
            for (let j = i + 1; j < buttons.length; j++) {
              const [a, b] = [buttons[i], buttons[j]];
              const overlap = Math.min(a.right, b.right) - Math.max(a.x, b.x) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.y, b.y) > 0.5;
              expect(overlap, `${a.name} and ${b.name} ${when}`).toBe(false);
            }
          }
        };
        await check('live');
        await page.locator('[data-jump="back"]').tap();
        await expect.poll(() => timelineMode(page), { timeout: 10_000 }).toBe('recorded');
        await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toMatch(/^(playing|paused)$/);
        if ((await picture(page)).kind !== 'paused') await page.locator('[data-camera-dock] .play').tap();
        await expect.poll(async () => (await picture(page)).kind, { timeout: 10_000 }).toBe('paused');
        await check('paused');
        await policy(`buttons at ${viewport.width}×${viewport.height}`);
      } finally {
        await context.close();
      }
    });
  }

  test('the dock’s parts do not overlap at 1440, 760, 390 and 320 wide', async ({ context, page }) => {
    const policy = await open(context, page, ids[0], 40 * S, 1440);
    for (const width of [1440, 760, 390, 320]) {
      await page.setViewportSize({ width, height: 900 });
      await page.waitForTimeout(300);
      for (const mode of ['live', 'recorded'] as const) {
        if (mode === 'recorded') await expectJump(page, () => page.locator('[data-jump="back"]').click(), (r) => from(r) - 30 * S, 1.5 * S);
        const boxes = await page.evaluate(() => {
          const parts = ['[data-dock-status]', '[data-dock-edge]', '[data-dock-zoom]', '[data-dock-transport]', '[data-dock-actions]'];
          return parts.flatMap((selector) => {
            const el = document.querySelector(selector);
            if (!el) return [];
            const r = el.getBoundingClientRect();
            return [{ selector, x: r.x, y: r.y, right: r.right, bottom: r.bottom, width: r.width }];
          }).filter((b) => b.width > 0);
        });
        for (const b of boxes) {
          expect(b.x, `${b.selector} at ${width} ${mode}`).toBeGreaterThanOrEqual(0);
          expect(b.right, `${b.selector} at ${width} ${mode}`).toBeLessThanOrEqual(width + 0.5);
        }
        for (let i = 0; i < boxes.length; i++) {
          for (let j = i + 1; j < boxes.length; j++) {
            const [a, b] = [boxes[i], boxes[j]];
            const overlap = Math.min(a.right, b.right) - Math.max(a.x, b.x) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.y, b.y) > 0.5;
            expect(overlap, `${a.selector} and ${b.selector} at ${width} ${mode}`).toBe(false);
          }
        }
        // Every button of the transport and the actions inside its own box, none cut off.
        const cut = await page.evaluate(() => [...document.querySelectorAll('[data-dock-transport] > *, [data-dock-actions] .action')].filter((e) => {
          const r = e.getBoundingClientRect();
          return r.width > 0 && (r.right > window.innerWidth + 0.5 || r.x < -0.5);
        }).length);
        expect(cut, `cut off at ${width} ${mode}`).toBe(0);
        // Narrow, the actions share the transport's row (a short phone keeps the room for its events list).
        if (width < 760) {
          const [transport, actions] = boxes.filter((b) => b.selector === '[data-dock-transport]' || b.selector === '[data-dock-actions]');
          expect(Math.abs((transport.y + transport.bottom) / 2 - (actions.y + actions.bottom) / 2), `one row at ${width}`).toBeLessThanOrEqual(1);
        }
        if (mode === 'recorded') await expectJump(page, () => page.locator('[data-go-live]').click(), () => 'live');
      }
    }
    await policy('after the widths');
  });
});

test.describe('Save clip past the server’s size limit (its test switch lowers it to 200 kB)', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { serverEnv: { SW_TEST_EXPORT_MAX_BYTES: '200000' } });
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('a clip too large for one file: 413, nothing downloads, and the toast gives the server’s limits', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    const policy = await watch(page, 413);
    const downloads: Download[] = [];
    page.on('download', (d) => downloads.push(d));
    const id = fixture.cameras[0].id;
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await drawing(page);
    await covered(page);
    await footageOlderThan(page, 40 * S);
    const limits = await page.evaluate(async () => ((await (await fetch('/v0/info')).json()) as { limits: { export_max_bytes: number } }).limits.export_max_bytes);
    expect(limits).toBe(200_000);
    const head = page.waitForResponse((response) => response.request().method() === 'HEAD' && response.url().includes('/export?'));
    await page.locator('[data-save]').click();
    await menu(page, 'save').locator(`[data-save-length="${30 * S}"]`).click();
    expect((await head).status()).toBe(413);
    await expect(toast(page)).toHaveAttribute('data-dock-toast', 'save-failed');
    await expect(toast(page).locator('.toast-text')).toHaveText(/^This clip is too large for one file: the server saves at most 1 hour of video or 200 kB, with at most 128 gaps left out\. Try a shorter clip\.$/);
    await expect(page.locator('[data-toast-action]')).toHaveCount(0);
    await page.waitForTimeout(500);
    expect(downloads).toHaveLength(0);
    expect(await downloadLinks(page)).toEqual([]);
    // The 413 is the server's answer, not a page error; the console has none.
    await policy('after the refusal');
  });
});

// A tap on a cluster pill: the playhead goes to the start of the cluster's first event and the view
// fits the cluster, so its marks separate there; playback keeps its state (paused stays paused, playing plays on) and
// live leaves live. The server runs its test analysis so the screen shows events, and the test answers the incident
// list itself with five events 6 s apart, placed in the footage 100 s after its start, while the playhead is paused
// near the start (opened with `t`, as a link does) or live: at 24 h they are one pill, more than the fitted view's
// width away from the playhead, so a zoom that left the playhead where it was would show none of them.
test.describe('a tap on a cluster pill on the camera screen', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  let personCode = 0;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'mixed', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;
    const info = (await fixture.api<Info>('GET', '/info')).value;
    personCode = info.classes.find((c) => c.name === 'person')?.code ?? info.classes[0].code;
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  const GROUP_OFFSET_US = 100 * S;
  /** Five 4 s events 6 s apart, from `startUs`. */
  const groupAt = (startUs: number): IncidentItem[] => [0, 1, 2, 3, 4].map((i) => ({
    id: randomUUID(),
    camera_id: id,
    kind: 'object',
    classes: [personCode],
    start_us: startUs + i * 6 * S,
    end_us: startUs + i * 6 * S + 4 * S,
    activity_start_us: startUs + i * 6 * S,
    activity_end_us: startUs + i * 6 * S + 4 * S,
    track_ids: [],
    zone_ids: [],
    snapshot: null,
  }));
  const asTimeline = (items: readonly IncidentItem[]): TimelineEvent[] =>
    items.map((item) => ({ id: item.id, startUs: item.start_us, endUs: item.end_us!, classes: ['person'] }));

  /** Incident list requests asked for and not yet answered. */
  let unanswered = 0;
  /** Answers the incident list (not one incident) with `items()`, those overlapping the range asked for, in its order. */
  async function answerIncidents(page: Page, items: () => readonly IncidentItem[]) {
    unanswered = 0;
    await page.route(/\/v0\/incidents(\?|$)/, async (route) => {
      unanswered++;
      const url = new URL(route.request().url());
      const from = Number(url.searchParams.get('start_us') ?? -Infinity);
      const to = Number(url.searchParams.get('end_us') ?? Infinity);
      const order = url.searchParams.get('order') ?? 'desc';
      const found = items().filter((item) => (item.end_us ?? Infinity) > from && item.start_us < to)
        .sort((a, b) => (order === 'asc' ? a.start_us - b.start_us : b.start_us - a.start_us));
      try {
        await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: found, next_cursor: null }) });
      } finally {
        unanswered--;
      }
    });
  }

  /**
   * Opens the camera live with the panel up, waits for footage older than 150 s, then opens it again paused at 10 s
   * after the footage's start (`t` in the address) with the group answered, at 24 h. Returns the group.
   */
  async function openPausedFarFromGroup(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const policy = await watch(page);
    let group: IncidentItem[] = [];
    await answerIncidents(page, () => group);
    await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
    await covered(page);
    await expect.poll(async () => {
      const t = await readout(page);
      return t?.earliestUs == null ? 0 : t.nowUs - t.earliestUs;
    }, { timeout: 200_000, message: 'the footage is not getting older' }).toBeGreaterThan(150 * S);
    const oldestUs = (await readout(page)).earliestUs!;
    group = groupAt(oldestUs + GROUP_OFFSET_US);
    const t = oldestUs + 10 * S;
    await page.goto(`${fixture.origin}/camera/${id}?t=${t}&panel=1`);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 20_000 });
    await expect.poll(async () => (await readout(page)).events.trackEvents, { timeout: 15_000 }).toBe(group.length);
    await zoomOut(page);
    expect(Math.abs((await picture(page)).playheadUs - t)).toBeLessThanOrEqual(2 * S);
    expect(new URL(page.url()).searchParams.get('t')).toBe(String(t));
    return { group, policy };
  }

  /** The zoom slider to its end (24 h), or the phone-portrait span menu; the playhead's time stays. */
  async function zoomOut(page: Page) {
    const slider = page.locator('[data-zoom-slider]');
    if (await slider.count()) {
      await slider.focus();
      await page.keyboard.press('Home');
    } else {
      await page.locator('[data-span-button]').click();
      await page.locator('[data-span-option]', { hasText: '24 h' }).click();
    }
    await expect(screen(page)).toHaveAttribute('data-view-span-us', String(24 * 60 * MIN));
  }

  /** The track's items for `group` in the view on screen, at the track's pointer size, and where the track is. */
  async function trackLayout(page: Page, group: readonly IncidentItem[]) {
    const t = await readout(page);
    const pointer = (await page.locator('[data-camera-dock] .sw-track').getAttribute('data-pointer')) as PointerKind;
    const view = createTimelineView({ model: 'fixed', playheadUs: t.view.playheadUs, spanUs: t.view.spanUs, widthPx: t.view.widthPx });
    const box = (await track(page).boundingBox())!;
    return { items: buildTrackItems(asTimeline(group), view, pointer, t.nowUs).items, box, view };
  }

  /**
   * The one pill the group draws as, and the point on screen at its middle, once the track holds the group again: a
   * zoom to 24 h brings another day into range, so the track asks for its incidents again, and a press before they
   * are back finds no pill (it is then a release next to now, which goes live). With a mouse, the card under the
   * pointer says it is the cluster.
   */
  async function pillPoint(page: Page, group: readonly IncidentItem[], hover: boolean) {
    await page.waitForTimeout(300);
    await expect.poll(async () => unanswered === 0 && (await readout(page)).events.trackEvents === group.length, { timeout: 15_000 }).toBe(true);
    const { items, box } = await trackLayout(page, group);
    expect(items.map((item) => item.type)).toEqual(['cluster']);
    const pill = items[0] as ClusterPill;
    expect(pill.count).toBe(group.length);
    const point = { x: box.x + (pill.x1 + pill.x2) / 2, y: box.y + box.height / 2 };
    if (hover) {
      await page.mouse.move(point.x, point.y);
      await expect(page.locator('[data-camera-dock] .sw-card-layer')).toHaveAttribute('data-card-state', 'cluster');
    }
    return point;
  }

  /** After a tap: the playhead on the group's first event, recorded, and the group drawn as separate marks in view. */
  async function onFirstEvent(page: Page, group: readonly IncidentItem[], wide: number) {
    const firstUs = group[0].start_us;
    await expect(screen(page)).toHaveAttribute('data-timeline', 'recorded');
    await expect.poll(async () => Math.abs((await picture(page)).playheadUs - firstUs), { timeout: 10_000 }).toBeLessThanOrEqual(1.5 * S);
    const { items, view } = await trackLayout(page, group);
    expect(view.spanUs).toBeLessThan(wide);
    expect(items.map((item) => item.type)).toEqual(group.map(() => 'event'));
    for (const item of items) {
      expect(item.x1).toBeGreaterThanOrEqual(0);
      expect(item.x2).toBeLessThanOrEqual(view.widthPx);
    }
    return items;
  }

  test('a click on the pill, paused, playing and live: the playhead to its first event, its marks separate', async ({ context, page }) => {
    test.setTimeout(330_000);
    await page.setViewportSize({ width: 1440, height: 900 });
    const { group, policy } = await openPausedFarFromGroup(context, page);
    const wide = 24 * 60 * MIN;

    // Paused: the playhead goes to the first event and stays paused there.
    const point = await pillPoint(page, group, true);
    await page.mouse.click(point.x, point.y);
    const marks = await onFirstEvent(page, group, wide);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    expect(Math.abs((await picture(page)).pictureUs - group[0].start_us)).toBeLessThanOrEqual(1.5 * S);
    // The track draws them apart: the card over each mark is that event's, not the cluster's.
    const box = (await track(page).boundingBox())!;
    for (const mark of marks) {
      await page.mouse.move(box.x + (mark.x1 + mark.x2) / 2, box.y + box.height / 2);
      await expect(page.locator('[data-camera-dock] .sw-card-layer')).toHaveAttribute('data-card-state', 'event');
    }
    await page.mouse.move(box.x + box.width / 2, box.y - 200);
    // The picture moved away from the address's `t`, so it is dropped in place (the address does
    // not follow the playhead), and no event is selected by the tap.
    await expect.poll(() => new URL(page.url()).searchParams.get('t')).toBeNull();
    expect(new URL(page.url()).searchParams.get('ev')).toBeNull();

    // Playing: back out to 24 h, play, and tap again from a little later: it plays on from the first event.
    await zoomOut(page);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('ArrowRight');
    await expect.poll(async () => (await picture(page)).playheadUs - group[0].start_us, { timeout: 10_000 }).toBeGreaterThan(15 * S);
    await page.locator('[data-play]').click();
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    const again = await pillPoint(page, group, true);
    await page.mouse.click(again.x, again.y);
    await onFirstEvent(page, group, wide);
    await expect(screen(page)).toHaveAttribute('data-playback', 'playing', { timeout: 15_000 });
    await expect.poll(async () => (await picture(page)).pictureUs - group[0].start_us, { timeout: 10_000 }).toBeGreaterThan(2 * S);
    await page.locator('[data-play]').click();
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });

    // Live: Go live at 24 h, and tap: it leaves live for the first event.
    await page.locator('[data-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-timeline', 'live', { timeout: 10_000 });
    await zoomOut(page);
    const live = await pillPoint(page, group, true);
    await page.mouse.click(live.x, live.y);
    await onFirstEvent(page, group, wide);
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    await policy('after the taps');
  });

  test('a tap with a finger on the pill, paused, on a phone: the playhead to its first event, its marks separate', async ({ browser, browserName }) => {
    test.setTimeout(330_000);
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 844 } });
    try {
      const page = await context.newPage();
      const { group, policy } = await openPausedFarFromGroup(context, page);
      const point = await pillPoint(page, group, false);
      if (browserName === 'chromium') {
        // Raw touch points through Chrome's DevTools protocol.
        const cdp: CDPSession = await context.newCDPSession(page);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ id: 1, x: Math.round(point.x), y: Math.round(point.y) }] });
        await page.waitForTimeout(60);
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await cdp.detach();
      } else {
        // WebKit cannot drive a touch screen from a test: a finger's pointer events, dispatched on the track.
        await page.evaluate(({ x, y }) => {
          const target = document.querySelector('[data-camera-dock] .sw-gestures')!;
          const init = { bubbles: true, cancelable: true, pointerId: 1, pointerType: 'touch', isPrimary: true, button: 0, clientX: x, clientY: y };
          target.dispatchEvent(new PointerEvent('pointerdown', { ...init, buttons: 1 }));
          target.dispatchEvent(new PointerEvent('pointerup', { ...init, buttons: 0 }));
        }, point);
      }
      await onFirstEvent(page, group, 24 * 60 * MIN);
      await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
      await expect.poll(() => new URL(page.url()).searchParams.get('t')).toBeNull();
      await policy('after the tap');
    } finally {
      await context.close();
    }
  });
});
