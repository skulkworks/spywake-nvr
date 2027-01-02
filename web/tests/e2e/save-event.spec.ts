import { expect, test, type BrowserContext, type Download, type Locator, type Page, type Request, type Route } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Save event, in the events browser's player (its header's button) and on the camera screen (first in
// the Save clip menu), against a loopback fixture server with one simulated camera and scripted detections: two walks
// 20 s apart (one grouped row of two clips) and a third more than a minute later (a row of its own). Every
// context goes through useLoopbackApp before its first page, and every browser is the project's
// (playwright.config.ts), so nothing outside 127.0.0.1 is contacted.
//
// Pictures: nothing here opens, decodes, attaches or keeps a picture of a camera, nor any screenshot. A saved clip is
// read in Chrome as a stream for its length and its 'ftyp' box name, and is written nowhere by the test. Every other
// check is on the requests the page makes, the links it hands the browser to save, and DOM state and text.
//
// Downloads in WebKit: as camera-transport.spec.ts says, Playwright's WebKit starts no download for a same-origin
// link with the download attribute on this loopback server, so WebKit checks the link the page hands the browser and
// the HEAD's answer, and Chrome also reads the clip. A format change needs a camera that changes codec or size while
// recording, which the fixture's cameras do not do, so the messages test answers the page's requests itself, as the
// server would (save-event.test.ts covers every sentence).

const S = 1_000_000;
type Box = [number, number, number, number];
/** One frame interval of the fixture's 20 fps main stream. */
const MAIN_FRAME_US = 50_000;

type TestWindow = Window & {
  swDiagnostics?: boolean;
  swEventsBrowser?: () => { rows: number; loading: boolean; complete: boolean };
  __cspViolations?: string[];
  __downloadLinks?: { href: string; download: string }[];
};

const toast = (page: Page) => page.locator('[data-dock-toast]');
const downloadLinks = (page: Page) => page.evaluate(() => (window as TestWindow).__downloadLinks ?? []);

/**
 * Collects content-policy violations, style elements, page errors and console errors (but a refused export's line,
 * for the statuses the test answers with), records the download links the page clicks, and turns the page's
 * diagnostics on before it loads.
 */
async function watch(page: Page, refusals: readonly number[] = []) {
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() !== 'error') return;
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(message.text());
    if (failed && refusals.includes(Number(failed[1])) && message.location().url.includes('/export?')) return;
    errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    w.swDiagnostics = true;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
    const saved: { href: string; download: string }[] = [];
    w.__downloadLinks = saved;
    const click = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function (this: HTMLAnchorElement) {
      if (this.hasAttribute('download')) saved.push({ href: this.href, download: this.download });
      return click.call(this);
    };
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({ violations: (window as TestWindow).__cspViolations ?? [], styleElements: document.querySelectorAll('style').length }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0 });
    expect(errors, where).toEqual([]);
  };
}

/** A time in the server's zone as the page writes it (HH:MM:SS), and as a file name writes it. */
async function zoned(page: Page, us: number) {
  return page.evaluate(async (at) => {
    const info = (await (await fetch('/v0/info')).json()) as { timezone: string };
    const parts = Object.fromEntries(new Intl.DateTimeFormat('en-GB', {
      timeZone: info.timezone, year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
    }).formatToParts(new Date(Math.floor(at / 1000))).map((p) => [p.type, p.value]));
    return { time: `${parts.hour}:${parts.minute}:${parts.second}`, file: `${parts.year}-${parts.month}-${parts.day} ${parts.hour}-${parts.minute}-${parts.second}` };
  }, us);
}

/** Reads a download as a stream: its length and its first bytes. Nothing is written by the test. */
async function downloadBytes(download: Download, head = 16) {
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

/** An export request's query, as numbers where they are. */
function exportQuery(url: string) {
  const parsed = new URL(url);
  const query = Object.fromEntries(parsed.searchParams);
  return { path: parsed.pathname, keys: Object.keys(query).sort(), stream: query.stream, gaps: query.gaps, start: Number(query.start_us), end: Number(query.end_us) };
}

/** Waits until `screen` shows a picture of `item`: the event is selected and its recording plays. */
async function showsEvent(screen: Locator, item: IncidentItem) {
  await expect.poll(async () => {
    const picture = Number(await screen.getAttribute('data-picture-us'));
    return (await screen.getAttribute('data-selected-event')) === item.id && Number.isFinite(picture) && picture >= item.start_us - MAIN_FRAME_US;
  }, { timeout: 20_000, message: `the camera did not show event ${item.id}` }).toBe(true);
}

type FootageStream = { earliest_us: number } & Record<string, unknown>;
type MirrorEntry = { id: string; version: number; resource: { kind: string; data: { main?: FootageStream | null; sub?: FootageStream | null } } };
type Footage = 'as-recorded' | { mainFromUs: number } | 'sub-only';

/**
 * Rewrites one camera's footage entry in everything the mirror hands the page (the snapshot's pages and the events
 * socket's transactions), as the server would after retention moved its main stream's oldest footage (`mainFromUs`)
 * or with sub footage only. `set` changes it and resets the page's mirror (a recoverable reset: it keeps its entries
 * and takes a new snapshot), so the page reads the entry again at once.
 */
async function rewriteFootage(page: Page, cameraId: string) {
  let footage: Footage = 'as-recorded';
  let seen = false;
  const rewrite = (entry: MirrorEntry) => {
    if (entry.id !== cameraId || entry.resource.kind !== 'footage') return entry;
    seen = true;
    const data = entry.resource.data;
    if (footage === 'as-recorded') return entry;
    if (footage === 'sub-only') return { ...entry, resource: { ...entry.resource, data: { ...data, main: null, sub: data.sub ?? data.main } } };
    return { ...entry, resource: { ...entry.resource, data: { ...data, main: data.main ? { ...data.main, earliest_us: footage.mainFromUs } : null } } };
  };
  await page.route('**/v0/snapshot*', async (route) => {
    const response = await route.fetch();
    const body = await response.json() as { items: MirrorEntry[] };
    await route.fulfill({ response, json: { ...body, items: body.items.map(rewrite) } });
  });
  const toPage = new Set<(message: string) => void>();
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    const server = ws.connectToServer();
    server.onMessage((message) => {
      if (typeof message !== 'string') return ws.send(message);
      const event = JSON.parse(message) as { type: string; changes?: { op: string; entry?: MirrorEntry }[] };
      if (event.type !== 'transaction') return ws.send(message);
      ws.send(JSON.stringify({ ...event, changes: event.changes?.map((change) => (change.entry ? { ...change, entry: rewrite(change.entry) } : change)) }));
    });
    const send = (message: string) => ws.send(message);
    toPage.add(send);
    ws.onClose(() => toPage.delete(send));
  });
  return {
    seen: () => seen,
    set(next: Footage) {
      footage = next;
      for (const send of toPage) send(JSON.stringify({ type: 'reset', reason: 'slow_reader' }));
    },
  };
}

test.describe('Save event', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let camera: string;
  let name: string;
  let first: IncidentItem;
  let second: IncidentItem;
  let apart: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(480_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    camera = fixture.cameras[0].id;
    name = fixture.cameras[0].name;
    // Short pre and post roll, so each walk is an incident of its own.
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${camera}`);
    const settings = [
      ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
      { key: 'pre_roll_us', value: 2 * S },
      { key: 'post_roll_us', value: 3 * S },
    ];
    await fixture.api('PUT', `/cameras/${camera}`, {
      ...current.value.value,
      settings: { main: settings, sub: current.value.value.settings.sub },
    }, { 'If-Match': current.etag ?? '' });
    // The first walk 15 s on, so its range's 3 s before it is recorded (a range is moved to start at the main
    // stream's oldest footage, which the camera started recording moments ago).
    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 15 * S;
    const walk = (from: number) => ({ from_us: base + from * S, to_us: base + (from + 3) * S, from: [0.15, 0.35, 0.14, 0.3] as Box, to: [0.7, 0.35, 0.14, 0.3] as Box });
    await fixture.scriptAnalysis([walk(0), walk(20), walk(100)]);
    const incidents = async () => (await fixture.api<IncidentPage>('GET', `/incidents?cameras=${camera}&kinds=object&order=desc&limit=100`)).value.items;
    await expect.poll(async () => {
      const seen = await incidents();
      return seen.length >= 3 && seen.every((item) => item.end_us != null);
    }, { timeout: 300_000, message: 'three closed incidents' }).toBe(true);
    await fixture.scriptAnalysis([]);
    [apart, second, first] = await incidents();
    // One grouped row of the first two (activities under a minute apart), and a row of its own for the third.
    expect(second.activity_start_us - first.activity_end_us).toBeLessThan(60 * S);
    expect(apart.activity_start_us - second.activity_end_us).toBeGreaterThanOrEqual(60 * S);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  /**
   * A new device for each test that asks the server for an export (`own`), so no test's export reservation (10 s after
   * a HEAD) reaches another's; the tests that answer every export themselves share one device, since the server lets
   * an address sign in five times a minute.
   */
  let shared: Awaited<ReturnType<RecorderFixture['sessionCookie']>> | null = null;
  async function open(context: BrowserContext, page: Page, device: 'own' | 'shared' = 'shared') {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([device === 'own' ? await fixture.sessionCookie() : (shared ??= await fixture.sessionCookie())]);
    await page.setViewportSize({ width: 1440, height: 900 });
  }

  /** Runs `act` and gives the download in Chrome; in WebKit none starts (see the note at the top). */
  async function saving(page: Page, browserName: string, act: () => Promise<void>) {
    if (browserName === 'webkit') { await act(); return null; }
    const [download] = await Promise.all([page.waitForEvent('download'), act()]);
    return download;
  }

  test('the player’s Save event saves the grouped row whole, ± 3 s with gaps=skip, and its toast gives the focus back to it', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page, 'own');
    const policy = await watch(page);
    const exports: Request[] = [];
    page.on('request', (request) => { if (request.url().includes('/export?')) exports.push(request); });
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(async () => {
      const r = await page.evaluate(() => (window as TestWindow).swEventsBrowser?.() ?? null);
      return r !== null && !r.loading && r.complete && r.rows === 2;
    }, { timeout: 20_000, message: 'two rows' }).toBe(true);

    // The grouped row, opened at its first clip; the header names the row, and Save event comes before Open camera.
    await page.locator(`[data-event-row="${first.id}"]`).click();
    const screen = page.locator('[data-events-player] [data-camera-screen]');
    await showsEvent(screen, first);
    const header = page.locator('[data-events-player] .p-head');
    await expect(header.locator('[data-player-save-event], [data-open-camera]')).toHaveText(['Save event', 'Open camera ›']);
    const button = page.locator('[data-player-save-event]');
    await expect(button).toBeEnabled();

    const head = page.waitForResponse((response) => response.request().method() === 'HEAD' && response.url().includes('/export?'));
    const download = await saving(page, browserName, () => button.click());
    const answer = await head;
    expect(answer.status()).toBe(200);
    // The request: the main stream over the row from its first clip's start to its last clip's end, 3 s either side.
    const query = exportQuery(answer.url());
    expect(query).toEqual({
      path: `/v0/cameras/${camera}/export`, keys: ['end_us', 'gaps', 'start_us', 'stream'], stream: 'main', gaps: 'skip',
      start: first.start_us - 3 * S, end: second.end_us! + 3 * S,
    });
    // The link the page hands the browser is the same export, named by the exported start.
    await expect.poll(async () => (await downloadLinks(page)).length).toBe(1);
    const [link] = await downloadLinks(page);
    expect(link.href).toBe(answer.url());
    const headers = answer.headers();
    const fileName = `${name} ${(await zoned(page, Number(headers['x-start-us']))).file}.mp4`;
    expect(link.download).toBe(fileName);
    if (download) {
      expect(download.suggestedFilename()).toBe(fileName);
      const bytes = await downloadBytes(download);
      expect(bytes.head.subarray(4, 8).toString('latin1')).toBe('ftyp');
      expect(bytes.length).toBe(Number(headers['content-length']));
    }
    expect(exports.map((r) => r.method()).filter((m) => m !== 'GET')).toEqual(['HEAD']);

    // The toast, in the player above its dock: the camera and the exported interval (and what X-Gaps left out, if
    // anything: the camera records continuously, so normally nothing).
    const span = `${(await zoned(page, Number(headers['x-start-us']))).time}–${(await zoned(page, Number(headers['x-end-us']))).time}`;
    const leftOut = headers['x-gaps'] ? ' · (\\d+ minutes? )?\\d+ seconds? with no recording left out' : '';
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(`^Saving ${name} ${span} · MP4${leftOut}$`));
    await expect(page.locator('[data-toast-said]')).toHaveText(new RegExp(`^Saving ${name} ${span} · MP4`));
    // Closed from the keyboard, the toast gives the focus back to the button that started it.
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    await expect(button).toBeFocused();
    await policy('the player’s Save event');
  });

  test('on the camera screen Save event comes first in the Save clip menu: a clip opened on its own alone, a row picked in the list whole; E focuses it', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await open(context, page, 'own');
    const policy = await watch(page);
    // The second clip of the grouped row, from a link: one incident, so that clip alone.
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${second.id}&panel=1&events=1`);
    const screen = page.locator('[data-camera-screen]');
    await showsEvent(screen, second);
    await page.locator('[data-save]').click();
    const menu = page.locator('[data-dock-menu="save"]');
    await expect(menu.locator('[data-save-event]')).toHaveText(`Event ${(await zoned(page, second.start_us)).time}–${(await zoned(page, second.end_us!)).time}`);
    // First of the clips, after the snapshots and before the head and the lengths, which stay.
    await expect(menu.locator('button:not([data-save-snapshot])').first()).toHaveAttribute('data-save-event', '');
    await expect(menu.locator('[data-save-length]')).toHaveText(['30 s', '2 min', '10 min']);
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    // The grouped row picked in the camera's list: the whole row, from its first clip's start to its last clip's end.
    await page.locator(`[data-events] [data-event-row="${first.id}"]`).click();
    await showsEvent(screen, first);
    await page.locator('[data-save]').click();
    await expect(menu.locator('[data-save-event]')).toHaveText(`Event ${(await zoned(page, first.start_us)).time}–${(await zoned(page, second.end_us!)).time}`);
    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);

    // The event of its own, picked in the camera's list: E opens the menu on Save event, Enter saves it.
    await page.locator(`[data-event-row="${apart.id}"]`).click();
    await showsEvent(screen, apart);
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('e');
    await expect(menu.locator('[data-save-event]')).toBeFocused();
    await expect(menu.locator('[data-save-event]')).toHaveText(`Event ${(await zoned(page, apart.start_us)).time}–${(await zoned(page, apart.end_us!)).time}`);
    const head = page.waitForResponse((response) => response.request().method() === 'HEAD' && response.url().includes('/export?'));
    await saving(page, browserName, () => page.keyboard.press('Enter'));
    const answer = await head;
    expect(answer.status()).toBe(200);
    const asked = exportQuery(answer.url());
    expect(asked).toMatchObject({ stream: 'main', gaps: 'skip', start: apart.start_us - 3 * S });
    // Its end + 3 s, or now when that is still to come (this test run on its own, right after the fixture's last event closed).
    expect(asked.end).toBeGreaterThan(apart.end_us!);
    expect(asked.end).toBeLessThanOrEqual(apart.end_us! + 3 * S);
    await expect.poll(async () => (await downloadLinks(page)).map((l) => l.href)).toEqual([answer.url()]);
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(`^Saving ${name} \\d\\d:\\d\\d:\\d\\d–\\d\\d:\\d\\d:\\d\\d · MP4`));
    // The toast's focus goes back to Save clip, which started it (from its menu), when it is closed from the keyboard.
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    await expect(page.locator('[data-save]')).toBeFocused();
    await policy('the camera screen’s Save event');
  });

  test('the player’s Save event saves the row its header shows, not a mark picked in the player that the list does not hold', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page);
    // The browser's own list pages (no `cameras`; the player's track and the camera's list ask with its camera) leave
    // out the second clip, so the browser's row for the first is that clip alone, and the second's mark on the
    // player's track is an incident the list does not hold.
    await page.route((url) => url.pathname === '/v0/incidents' && !url.searchParams.has('cameras'), async (route) => {
      const response = await route.fetch();
      const body = await response.json() as IncidentPage;
      await route.fulfill({ response, json: { ...body, items: body.items.filter((item) => item.id !== second.id) } });
    });
    await page.goto(`${fixture.origin}/events`);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    const track = page.locator('[data-events-player] [data-camera-dock] .sw-gestures');
    await page.locator(`[data-events-browser] [data-event-row="${first.id}"]`).click();
    await showsEvent(embedded, first);
    await page.locator('[data-events-player] [data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(embedded).toHaveAttribute('data-view-span-us', String(5 * 60 * S));

    // The second clip's mark, its lookup held: the player plays it, the header still shows the first clip's row.
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    await page.route(`**/v0/incidents/${second.id}`, async (route) => {
      await held;
      await route.fallback();
    });
    const box = (await track.boundingBox())!;
    const view = await embedded.evaluate((el) => ({ start: Number(el.getAttribute('data-view-start-us')), span: Number(el.getAttribute('data-view-span-us')) }));
    const x = box.x + (((second.start_us + second.end_us!) / 2 - view.start) / view.span) * box.width;
    await page.mouse.move(x, box.y + box.height / 2);
    await expect(track).toHaveAttribute('data-over-event', 'true');
    await page.mouse.click(x, box.y + box.height / 2);
    await expect(embedded).toHaveAttribute('data-selected-event', second.id);
    await expect(page.locator('[data-player-meta]')).toContainText((await zoned(page, first.start_us)).time);

    // Save event saves the row the header shows: the first clip alone, 3 s either side. The export is answered here: the
    // request is the point, and in WebKit, which starts no download, the earlier tests' HEADs may still hold both of
    // the server's export slots for their 10 s.
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const { start, end } = exportQuery(route.request().url());
      const headers = { 'cache-control': 'no-store', 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': '' };
      await route.fulfill({ status: 200, headers: route.request().method() === 'HEAD' ? headers : { ...headers, 'content-type': 'video/mp4' }, body: '' });
    });
    const head = page.waitForRequest((request) => request.method() === 'HEAD' && request.url().includes('/export?'));
    await page.locator('[data-player-save-event]').click();
    expect(exportQuery((await head).url())).toMatchObject({ start: first.start_us - 3 * S, end: first.end_us! + 3 * S, gaps: 'skip' });
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(`^Saving ${name} `));
    release();
    await page.unroute(`**/v0/incidents/${second.id}`);
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('the header’s row');
  });

  test('messages: a format change saves the event in parts, part 2 is kept across a 429, and X-Gaps is said', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [409, 429]);
    // The page's export requests, answered here as the server would: the HEADs by the plan below, the GETs (the
    // downloads, in Chrome) with an empty body.
    const heads: { start: number; end: number }[] = [];
    let changeUs = 0;
    let partTwo: 'refuse' | 'accept' = 'refuse';
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const request = route.request();
      if (request.method() !== 'HEAD') return route.fulfill({ status: 200, headers: { 'content-type': 'video/mp4', 'cache-control': 'no-store' }, body: '' });
      const { start, end } = exportQuery(request.url());
      heads.push({ start, end });
      const plain = { 'cache-control': 'no-store' };
      if (heads.length === 1) changeUs = Math.round((start + end) / 2);
      if (start < changeUs && end > changeUs) {
        return route.fulfill({ status: 409, headers: { ...plain, 'X-Error-Code': 'format_change', 'X-Format-Change-Us': String(changeUs) }, body: '' });
      }
      if (start >= changeUs && partTwo === 'refuse') return route.fulfill({ status: 429, headers: { ...plain, 'X-Error-Code': 'rate_limited' }, body: '' });
      const gaps = start >= changeUs ? `${start + S}-${start + 3 * S}` : '';
      return route.fulfill({ status: 200, headers: { ...plain, 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': gaps }, body: '' });
    });
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${apart.id}&panel=1&events=1`);
    const screen = page.locator('[data-camera-screen]');
    await showsEvent(screen, apart);
    await page.locator('[data-save]').click();
    await page.locator('[data-save-event]').click();

    // The whole event, refused; the part before the change, asked at once and saved; nothing after it asked. (Its end
    // + 3 s is now at the latest, where it is when this test runs right after the fixture's last event closed.)
    await expect.poll(() => heads.length).toBe(2);
    const { start, end } = heads[0];
    expect(start).toBe(apart.start_us - 3 * S);
    expect(end).toBeLessThanOrEqual(apart.end_us! + 3 * S);
    expect(heads).toEqual([{ start, end }, { start, end: changeUs }]);
    await expect.poll(async () => (await downloadLinks(page)).length).toBe(1);
    expect(exportQuery((await downloadLinks(page))[0].href)).toMatchObject({ start, end: changeUs, gaps: 'skip' });
    const t = async (us: number) => (await zoned(page, us)).time;
    await expect(toast(page).locator('.toast-text'))
      .toHaveText(`Saving ${name} ${await t(start)}–${await t(changeUs)} · MP4 · part 1 of the event: the camera’s video format changes at ${await t(changeUs)}`);
    const action = page.locator('[data-toast-action]');
    await expect(action).toHaveText('Save part 2');

    // Part 2 while the slot is still part 1's: the refusal says so, and the button stays.
    await action.click();
    await expect.poll(() => heads.length).toBe(3);
    expect(heads[2]).toEqual({ start: changeUs, end });
    await expect(toast(page).locator('.toast-text')).toHaveText('The last clip was asked for moments ago. Try again in a few seconds, or when its download has finished.');
    await expect(action).toHaveText('Save part 2');

    // Asked again, it is saved, and the toast says what X-Gaps left out.
    partTwo = 'accept';
    await action.click();
    await expect.poll(() => heads.length).toBe(4);
    expect(heads[3]).toEqual({ start: changeUs, end });
    await expect.poll(async () => (await downloadLinks(page)).length).toBe(2);
    expect(exportQuery((await downloadLinks(page))[1].href)).toMatchObject({ start: changeUs, end, gaps: 'skip' });
    await expect(toast(page).locator('.toast-text'))
      .toHaveText(`Saving ${name} ${await t(changeUs)}–${await t(end)} · MP4 · 2 seconds with no recording left out · part 2 of the event`);
    await expect(page.locator('[data-toast-action]')).toHaveCount(0);
    // Started from Save clip's menu and continued with the mouse on the toasts' buttons (which WebKit does not focus):
    // the last toast, closed from the keyboard, gives the focus back to Save clip.
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    await expect(page.locator('[data-save]')).toBeFocused();
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('the parts of an event');
  });

  test('a pending part stays in the Save clip menu after its toast has gone, until it is saved or dismissed', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [409]);
    // Every export request answered here: the whole event crosses a change in its middle; each part is accepted.
    const heads: { start: number; end: number }[] = [];
    let changeUs = 0;
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const request = route.request();
      if (request.method() !== 'HEAD') return route.fulfill({ status: 200, headers: { 'content-type': 'video/mp4', 'cache-control': 'no-store' }, body: '' });
      const { start, end } = exportQuery(request.url());
      heads.push({ start, end });
      if (heads.length === 1) changeUs = Math.round((start + end) / 2);
      const plain = { 'cache-control': 'no-store' };
      if (start < changeUs && end > changeUs) {
        return route.fulfill({ status: 409, headers: { ...plain, 'X-Error-Code': 'format_change', 'X-Format-Change-Us': String(changeUs) }, body: '' });
      }
      return route.fulfill({ status: 200, headers: { ...plain, 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': '' }, body: '' });
    });
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${apart.id}&panel=1&events=1`);
    await showsEvent(page.locator('[data-camera-screen]'), apart);
    const item = page.locator('[data-save-event]');
    const whole = `Event ${(await zoned(page, apart.start_us)).time}–${(await zoned(page, apart.end_us!)).time}`;

    // Part 1 saved; its toast offers part 2, and goes after its time (12 s with a button) without being used.
    await page.locator('[data-save]').click();
    await item.click();
    await expect(page.locator('[data-toast-action]')).toHaveText('Save part 2');
    // The event's range, as first asked (its end + 3 s is now at the latest, which is where it is when this test runs
    // right after the fixture's last event closed).
    const { start, end } = heads[0];
    expect(start).toBe(apart.start_us - 3 * S);
    await expect(toast(page)).toHaveCount(0, { timeout: 15_000 });
    // The menu still offers it, for the event it would save.
    await page.locator('[data-save]').click();
    await expect(item).toHaveText(`${whole} · part 2`);
    await item.click();
    await expect.poll(() => heads.length).toBe(3);
    expect(heads[2]).toEqual({ start: changeUs, end });
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(` · part 2 of the event$`));
    // Saved: the menu offers the whole event again.
    await page.locator('[data-save]').click();
    await expect(item).toHaveText(whole);

    // Dismissed: the event again, part 1 again, its toast closed with its close button; part 2 is not kept.
    await item.click();
    await expect.poll(() => heads.length).toBe(5);
    expect(heads.slice(3).map((h) => h.start)).toEqual([start, start]);
    expect(heads[4].end).toBe(changeUs);
    await expect(page.locator('[data-toast-action]')).toHaveText('Save part 2');
    await page.locator('[data-toast-close]').click();
    await page.locator('[data-save]').click();
    await expect(item).toHaveText(whole);
    await page.keyboard.press('Escape');
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('a pending part');
  });

  test('every save of an event goes by one check: footage that retention has taken, or main footage known absent, asks nothing and says why', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [409]);
    const footage = await rewriteFootage(page, camera);
    // Every export request answered here: the whole event crosses a change in its middle; each part is accepted.
    const heads: { start: number; end: number }[] = [];
    let changeUs = 0;
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const request = route.request();
      if (request.method() !== 'HEAD') return route.fulfill({ status: 200, headers: { 'content-type': 'video/mp4', 'cache-control': 'no-store' }, body: '' });
      const { start, end } = exportQuery(request.url());
      heads.push({ start, end });
      if (heads.length === 1) changeUs = Math.round((start + end) / 2);
      const plain = { 'cache-control': 'no-store' };
      if (start < changeUs && end > changeUs) {
        return route.fulfill({ status: 409, headers: { ...plain, 'X-Error-Code': 'format_change', 'X-Format-Change-Us': String(changeUs) }, body: '' });
      }
      return route.fulfill({ status: 200, headers: { ...plain, 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': '' }, body: '' });
    });
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${apart.id}&panel=1&events=1`);
    await showsEvent(page.locator('[data-camera-screen]'), apart);
    expect(footage.seen(), 'the camera’s footage entry passes through the test').toBe(true);
    const item = page.locator('[data-save-event]');
    const gone = 'This event’s footage is no longer kept';
    const menuItem = async (enabled: boolean, title: string | RegExp) => {
      await page.locator('[data-save]').click();
      if (enabled) await expect(item).toBeEnabled();
      else await expect(item).toBeDisabled();
      await expect(item).toHaveAttribute('title', title);
      await page.keyboard.press('Escape');
      await expect(page.locator('[data-dock-menu="save"]')).toHaveCount(0);
    };

    // Part 1 saved, part 2 offered on the toast and in the menu.
    await page.locator('[data-save]').click();
    await item.click();
    await expect(page.locator('[data-toast-action]')).toHaveText('Save part 2');
    const { end } = heads[0];
    expect(heads).toHaveLength(2);

    // Retention moves the main stream's oldest footage past part 2: the menu's part is off, with why, and the toast's
    // button asks nothing either and says why.
    footage.set({ mainFromUs: end + 10 * S });
    await menuItem(false, gone);
    await page.locator('[data-toast-action]').click();
    await expect(toast(page).locator('.toast-text')).toHaveText(gone);
    expect(heads).toHaveLength(2);
    // The footage as recorded again: part 2 is offered again, with its hint.
    footage.set('as-recorded');
    await menuItem(true, /^The rest of the event, from /);

    // The mirror says this camera has sub footage and no main footage: off as well (sub footage alone is not enough).
    footage.set('sub-only');
    await menuItem(false, gone);
    // The Save clip lengths go by the same check: off, with the same words.
    await page.locator('[data-save]').click();
    await expect(page.locator('[data-save-length]')).toHaveCount(3);
    for (const length of await page.locator('[data-save-length]').all()) {
      await expect(length).toBeDisabled();
      await expect(length).toHaveAttribute('title', 'This footage is no longer kept');
    }
    await page.keyboard.press('Escape');
    expect(heads).toHaveLength(2);
    footage.set('as-recorded');
    await menuItem(true, /^The rest of the event, from /);
    // And saved, the part as it was.
    await page.locator('[data-save]').click();
    await item.click();
    await expect.poll(() => heads.length).toBe(3);
    expect(heads[2]).toEqual({ start: changeUs, end });

    // The events browser's header goes by the same check.
    await page.goto(`${fixture.origin}/events`);
    await page.locator(`[data-events-browser] [data-event-row="${apart.id}"]`).click();
    await showsEvent(page.locator('[data-events-player] [data-camera-screen]'), apart);
    const header = page.locator('[data-player-save-event]');
    await expect(header).toBeEnabled();
    footage.set({ mainFromUs: apart.end_us! + 10 * S });
    await expect(header).toBeDisabled();
    await expect(header).toHaveAttribute('title', gone);
    footage.set('sub-only');
    await expect(header).toBeDisabled();
    await expect(header).toHaveAttribute('title', gone);
    footage.set('as-recorded');
    await expect(header).toBeEnabled();
    await expect(header).toHaveAttribute('title', 'Save the event with 3 seconds either side');
    expect(heads).toHaveLength(3);
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('one check for every save');
  });

  test('a pending part belongs to its event and the sign-in: it outlasts another event picked, another event’s failed save, and leaving the camera screen', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [403, 409]);
    // Every export request answered here: the event of its own crosses a change in its middle, and each of its parts is
    // accepted; the grouped row is refused for good (403).
    const heads: { start: number; end: number }[] = [];
    let changeUs = 0;
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const request = route.request();
      if (request.method() !== 'HEAD') return route.fulfill({ status: 200, headers: { 'content-type': 'video/mp4', 'cache-control': 'no-store' }, body: '' });
      const { start, end } = exportQuery(request.url());
      heads.push({ start, end });
      const plain = { 'cache-control': 'no-store' };
      if (start < apart.start_us - 10 * S) return route.fulfill({ status: 403, headers: { ...plain, 'X-Error-Code': 'forbidden' }, body: '' });
      if (changeUs === 0) changeUs = Math.round((start + end) / 2);
      if (start < changeUs && end > changeUs) {
        return route.fulfill({ status: 409, headers: { ...plain, 'X-Error-Code': 'format_change', 'X-Format-Change-Us': String(changeUs) }, body: '' });
      }
      return route.fulfill({ status: 200, headers: { ...plain, 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': '' }, body: '' });
    });
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${apart.id}&panel=1&events=1`);
    const screen = page.locator('[data-camera-screen]');
    await showsEvent(screen, apart);
    const item = page.locator('[data-save-event]');
    const t = async (us: number) => (await zoned(page, us)).time;
    const whole = `Event ${await t(apart.start_us)}–${await t(apart.end_us!)}`;
    const rowText = `Event ${await t(first.start_us)}–${await t(second.end_us!)}`;
    const menuSays = async (text: string) => {
      await page.locator('[data-save]').click();
      await expect(item).toHaveText(text);
      await page.keyboard.press('Escape');
      await expect(page.locator('[data-dock-menu="save"]')).toHaveCount(0);
    };

    // Part 1 saved, part 2 offered.
    await page.locator('[data-save]').click();
    await item.click();
    await expect(page.locator('[data-toast-action]')).toHaveText('Save part 2');
    const { end } = heads[0];
    expect(heads).toHaveLength(2);

    // Another event picked (the grouped row, in the camera's list): its own item, no part; its save refused for good.
    await page.locator(`[data-events] [data-event-row="${first.id}"]`).click();
    await showsEvent(screen, first);
    await menuSays(rowText);
    await page.locator('[data-save]').click();
    await item.click();
    await expect.poll(() => heads.length).toBe(3);
    expect(heads[2].start).toBe(first.start_us - 3 * S);
    await expect(page.locator('[data-toast-action]')).toHaveCount(0);
    // Back to the first event (its row in the list, a row of one clip): part 2 still offered.
    await page.locator(`[data-events] [data-event-row="${apart.id}"]`).click();
    await showsEvent(screen, apart);
    await menuSays(`${whole} · part 2`);

    // The camera screen left for the grid (Esc takes the panel down, then goes back), and opened again from its tile,
    // the event picked again in its list: part 2 still offered, and saved as offered.
    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('Escape');
    await expect(screen).toHaveAttribute('data-panel', 'down');
    await page.keyboard.press('Escape');
    await expect(screen).toHaveAttribute('data-events-panel', 'down');
    await page.keyboard.press('Escape');
    await expect(page).toHaveURL(`${fixture.origin}/`);
    await expect(screen).toHaveCount(0);
    await page.locator(`a.tile[data-camera="${camera}"]`).click();
    await expect(screen).toBeVisible();
    if ((await screen.getAttribute('data-panel')) !== 'up') await page.locator('[data-timeline-button]').click();
    await expect(screen).toHaveAttribute('data-panel', 'up');
    // Opened from its tile it has the picture alone: V for its events.
    await page.keyboard.press('v');
    await page.locator(`[data-events] [data-event-row="${apart.id}"]`).click();
    await showsEvent(screen, apart);
    await menuSays(`${whole} · part 2`);
    await page.locator('[data-save]').click();
    await item.click();
    await expect.poll(() => heads.length).toBe(4);
    expect(heads[3]).toEqual({ start: changeUs, end });
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(` · part 2 of the event$`));
    await menuSays(whole);
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('a pending part kept for its event');
  });

  test('part 2 resumed from the player’s Save clip menu after the toast has gone gives the focus back to the header’s button that started the save', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const policy = await watch(page, [409]);
    // Every export request answered here: the event crosses a change in its middle; each part is accepted.
    const heads: { start: number; end: number }[] = [];
    let changeUs = 0;
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const request = route.request();
      if (request.method() !== 'HEAD') return route.fulfill({ status: 200, headers: { 'content-type': 'video/mp4', 'cache-control': 'no-store' }, body: '' });
      const { start, end } = exportQuery(request.url());
      heads.push({ start, end });
      if (heads.length === 1) changeUs = Math.round((start + end) / 2);
      const plain = { 'cache-control': 'no-store' };
      if (start < changeUs && end > changeUs) {
        return route.fulfill({ status: 409, headers: { ...plain, 'X-Error-Code': 'format_change', 'X-Format-Change-Us': String(changeUs) }, body: '' });
      }
      return route.fulfill({ status: 200, headers: { ...plain, 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': '' }, body: '' });
    });
    await page.goto(`${fixture.origin}/events`);
    await page.locator(`[data-events-browser] [data-event-row="${apart.id}"]`).click();
    const player = page.locator('[data-events-player]');
    await showsEvent(player.locator('[data-camera-screen]'), apart);
    const header = page.locator('[data-player-save-event]');

    // Started from the header's button: part 1 saved, part 2 offered; the toast goes after its time unused.
    await header.click();
    await expect(page.locator('[data-toast-action]')).toHaveText('Save part 2');
    const { end } = heads[0];
    await expect(toast(page)).toHaveCount(0, { timeout: 15_000 });
    // Part 2 from the player's Save clip menu, with the mouse.
    await player.locator('[data-save]').click();
    const item = player.locator('[data-save-event]');
    await expect(item).toHaveText(/ · part 2$/);
    await item.click();
    await expect.poll(() => heads.length).toBe(3);
    expect(heads[2]).toEqual({ start: changeUs, end });
    await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(` · part 2 of the event$`));
    // Its toast, closed from the keyboard, gives the focus back to the header's button, which started the save.
    await page.locator('[data-toast-close]').focus();
    await page.keyboard.press('Enter');
    await expect(toast(page)).toHaveCount(0);
    await expect(header).toBeFocused();
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('the opener of a resumed part');
  });

  test('a row tapped in the events browser on a phone opens the camera with pick=row, and Save event there saves the whole row, after a reload too', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    await page.setViewportSize({ width: 390, height: 844 });
    const policy = await watch(page);
    // Every export request answered here, accepted: the request is the point.
    const heads: { start: number; end: number }[] = [];
    await page.route('**/v0/cameras/*/export?*', async (route: Route) => {
      const request = route.request();
      const { start, end } = exportQuery(request.url());
      if (request.method() === 'HEAD') heads.push({ start, end });
      const headers = { 'cache-control': 'no-store', 'X-Start-Us': String(start), 'X-End-Us': String(end), 'X-Gaps': '' };
      await route.fulfill({ status: 200, headers: request.method() === 'HEAD' ? headers : { ...headers, 'content-type': 'video/mp4' }, body: '' });
    });
    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-browser]')).toHaveAttribute('data-compact', 'true');
    // The grouped row, tapped: the camera view at its first clip, as a row.
    await page.locator(`[data-events-browser] [data-event-row="${first.id}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/camera/${camera}?ev=${first.id}&pick=row&panel=1`);
    const screen = page.locator('[data-camera-screen]');
    const rowText = `Event ${(await zoned(page, first.start_us)).time}–${(await zoned(page, second.end_us!)).time}`;
    const item = page.locator('[data-save-event]');
    for (const when of ['opened from the row', 'after a reload']) {
      await showsEvent(screen, first);
      await page.locator('[data-save]').click();
      await expect(item, when).toHaveText(rowText);
      await item.click();
      await expect.poll(() => heads.length).toBe(when === 'opened from the row' ? 1 : 2);
      // The whole row, from its first clip's start to its last clip's end, 3 s either side.
      expect(heads.at(-1), when).toEqual({ start: first.start_us - 3 * S, end: second.end_us! + 3 * S });
      await expect(toast(page).locator('.toast-text')).toHaveText(new RegExp(`^Saving ${name} `));
      await expect(page).toHaveURL(`${fixture.origin}/camera/${camera}?ev=${first.id}&pick=row&panel=1`);
      if (when === 'opened from the row') await page.reload();
    }
    // A plain link to the row's second clip: that clip alone.
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${second.id}&panel=1&events=1`);
    await showsEvent(screen, second);
    await page.locator('[data-save]').click();
    await expect(item).toHaveText(`Event ${(await zoned(page, second.start_us)).time}–${(await zoned(page, second.end_us!)).time}`);
    await page.keyboard.press('Escape');
    await page.unroute('**/v0/cameras/*/export?*');
    await policy('a row opened on a phone');
  });
});
