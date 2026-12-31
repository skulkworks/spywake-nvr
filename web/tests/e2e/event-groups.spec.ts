import { expect, test, type BrowserContext, type Cookie, type Locator, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Grouped event rows and subject thumbnails, in the events browser and the camera's events list, against
// a loopback fixture server with one simulated camera and scripted detections: four small walks, each less than a
// minute after the last, about 122 s from the first's start to the last's end (one grouped row of four clips, each
// snapshot with a subject crop) and, more than a minute later, a walk too large to crop (a row of its own, whole
// picture). Every context goes through useLoopbackApp before its first page, and every browser is
// the project's (playwright.config.ts), so nothing outside 127.0.0.1 is contacted. Nothing here saves, opens or
// attaches any screenshot, video or picture: assertions read DOM state, attributes (`data-picture-us`, never the
// picture), the page's readouts and the requests the page sends for thumbnails, never the images.

const S = 1_000_000;
/** One frame interval of the fixture's 20 fps main stream. */
const MAIN_FRAME_US = 50_000;
/** A row's thumbnail slot on a wide screen, in CSS pixels (`--sw-ev-thumb-w`); the browser draws at 1 device pixel per CSS pixel here. */
const SLOT_PX = 88;

type TestWindow = Window & {
  swDiagnostics?: boolean;
  swScreenLog?: ScreenState[];
  swEventsBrowser?: () => { rows: number; loading: boolean; complete: boolean; selectedId: string | null };
};
type Box = [number, number, number, number];

function walk(fromUs: number, toUs: number, from: Box, to: Box) {
  return { from_us: fromUs, to_us: toUs, from, to };
}

async function incidents(fixture: RecorderFixture, camera: string): Promise<IncidentItem[]> {
  const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${camera}&kinds=object&order=desc&limit=100`);
  return res.value.items;
}

/** The smallest stored width at or above the slot's width in device pixels, else the largest. */
function storedWidth(widths: readonly number[]): number {
  const fit = [...widths].filter((w) => w >= SLOT_PX).sort((a, b) => a - b)[0];
  return fit ?? Math.max(...widths);
}

/** How far after a clip's start its first picture may be: well under the 7 s between the two closest clips' starts. */
const FIRST_PICTURE_WINDOW_US = 1_000_000;

/** One change of a camera screen's selection, playback state or picture time, as the page's log keeps it. */
type ScreenState = { sel: string; kind: string; pic: string };

/**
 * Waits until `screen` has `item` selected and has shown the first picture after the seek that opened it, then checks
 * that picture lies in [start − one frame, start + FIRST_PICTURE_WINDOW_US). It reads the page's log of the screen's
 * states (installed in `open`) from where the selection last became `item`, so a picture still on screen from the
 * clip before, or a picture of an earlier opening of the same clip, never counts.
 */
async function showsEvent(screen: Locator, item: IncidentItem) {
  let picture = NaN;
  await expect.poll(async () => {
    const log = await screen.page().evaluate(() => (window as TestWindow).swScreenLog ?? []);
    if (log.length === 0 || log[log.length - 1].sel !== item.id) return false;
    let run = log.length - 1;
    while (run > 0 && log[run - 1].sel === item.id) run--;
    const seek = log.findIndex((state, i) => i >= run && state.kind === 'seeking');
    if (seek < 0) return false;
    const shown = log.find((state, i) => i > seek && state.kind !== 'seeking' && state.pic !== '');
    if (!shown) return false;
    picture = Number(shown.pic);
    return true;
  }, { timeout: 20_000, message: `the camera did not open event ${item.id} with a fresh seek` }).toBe(true);
  expect(picture, `first picture of ${item.id}`).toBeGreaterThanOrEqual(item.start_us - MAIN_FRAME_US);
  expect(picture, `first picture of ${item.id}`).toBeLessThan(item.start_us + FIRST_PICTURE_WINDOW_US);
}

/** How many seeks the page's camera screens have sent to their recorded lanes (`swCameraTimelineCounters.seeksSent`). */
function seeksSent(page: Page) {
  return page.evaluate(() => (window as Window & { swCameraTimelineCounters?: { seeksSent?: number } }).swCameraTimelineCounters?.seeksSent ?? 0);
}

test.describe('Grouped event rows and subject thumbnails', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camera: string;
  /** Oldest first: the four grouped clips, then the one apart. */
  let first: IncidentItem;
  let second: IncidentItem;
  let third: IncidentItem;
  let fourth: IncidentItem;
  let apart: IncidentItem;
  /** The grouped row's bounds: the first clip's start to the last clip's end. */
  let groupStartUs: number;
  let groupEndUs: number;

  test.beforeAll(async () => {
    test.setTimeout(480_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camera = fixture.cameras[0].id;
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

    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 5 * S;
    // Four small walks, 6 s, 48 s and 51 s apart: cropped, one row running from 2 s before the first to 3 s after the
    // last, about 122 s (longer than the 75 s a five-minute view shows right of its playhead). A
    // walk 55 % of the picture wide, 68 s after the fourth: padded by a quarter each side it is wider than 80 % of the
    // picture, so the server makes no crop; it moves well clear of the picture's edges, so its
    // track counts as moved.
    const small = (from: number) => walk(base + from * S, base + (from + 3) * S, [0.15, 0.35, 0.14, 0.3], [0.7, 0.35, 0.14, 0.3]);
    await fixture.scriptAnalysis([
      small(0), small(9), small(60), small(114),
      walk(base + 185 * S, base + 188 * S, [0.05, 0.25, 0.55, 0.5], [0.4, 0.25, 0.55, 0.5]),
    ]);
    let seen: IncidentItem[] = [];
    try {
      await expect.poll(async () => {
        seen = await incidents(fixture, camera);
        return seen.length >= 5 && seen.every((item) => item.end_us != null && item.snapshot);
      }, { timeout: 300_000 }).toBe(true);
    } catch {
      const brief = seen.map((item) => ({
        start: (item.start_us - base) / S, end: item.end_us == null ? null : (item.end_us - base) / S,
        activity: [(item.activity_start_us - base) / S, (item.activity_end_us - base) / S], snapshot: item.snapshot ?? null,
      }));
      throw new Error(`five closed incidents with snapshots, seen: ${JSON.stringify(brief)}`);
    }
    await fixture.scriptAnalysis([]);
    [apart, fourth, third, second, first] = await incidents(fixture, camera);
    // The fixture is what the tests need: the first four each under a minute after the last with crops, running longer
    // than 75 s, and the fifth over a minute after them without one.
    const group = [first, second, third, fourth];
    for (let i = 1; i < group.length; i++) expect(group[i].activity_start_us - group[i - 1].activity_end_us).toBeLessThan(60 * S);
    for (const member of group) expect(member.snapshot?.subject?.widths.length).toBeGreaterThan(0);
    expect(apart.activity_start_us - fourth.activity_end_us).toBeGreaterThanOrEqual(60 * S);
    expect(apart.snapshot?.subject ?? null).toBeNull();
    groupStartUs = first.start_us;
    groupEndUs = Math.max(...group.map((member) => member.end_us!));
    expect(groupEndUs - groupStartUs).toBeGreaterThan(100 * S);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.addInitScript(() => {
      const test = window as TestWindow;
      test.swDiagnostics = true;
      // Every change of a camera screen's selection, playback state or picture time, in order (`showsEvent`).
      const log: ScreenState[] = [];
      test.swScreenLog = log;
      new MutationObserver((records) => {
        for (const el of new Set(records.map((record) => record.target as Element))) {
          if (!el.hasAttribute('data-camera-screen')) continue;
          log.push({
            sel: el.getAttribute('data-selected-event') ?? '',
            kind: el.getAttribute('data-playback') ?? '',
            pic: el.getAttribute('data-picture-us') ?? '',
          });
        }
      }).observe(document, { subtree: true, attributes: true, attributeFilter: ['data-selected-event', 'data-playback', 'data-picture-us'] });
    });
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    return errors;
  }

  const browserRows = (page: Page) => page.locator('[data-events-browser] [data-event-row]');
  const query = (page: Page) => new URL(page.url()).searchParams;

  test('events browser: a grouped row shows its clips, opens at its first clip, and ↑ ↓ step by row', async ({ context, page }) => {
    const errors = await open(context, page);
    await page.goto(`${fixture.origin}/events`);
    await expect.poll(() => browserRows(page).evaluateAll((els) => els.map((e) => e.getAttribute('data-event-row'))), { timeout: 20_000 })
      .toEqual([apart.id, first.id]);
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"]`);
    const single = page.locator(`[data-events-browser] [data-event-row="${apart.id}"]`);
    await expect(group).toHaveAttribute('data-clips', '4');
    await expect(group.locator('[data-row-clips]')).toHaveText('4 clips');
    await expect(group).toHaveAccessibleName(/, 4 clips$/);
    await expect(single).toHaveAttribute('data-clips', '1');
    await expect(single.locator('[data-row-clips]')).toHaveCount(0);
    // Counts stay incident counts: the section and the footer say 5, with two rows.
    await expect(page.locator('[data-events-browser] .sec-count').first()).toHaveText('5 events');
    await expect(page.locator('[data-events-total]')).toHaveText('5 events');

    // The group opens at its first clip.
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    await group.click();
    await expect.poll(() => query(page).get('ev')).toBe(first.id);
    await expect(group).toHaveAttribute('data-selected', 'true');
    await showsEvent(embedded, first);

    // ↑ ↓ step by row: up to the single row, down to the group's first clip, and nothing past the group.
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowUp');
    await expect.poll(() => query(page).get('ev')).toBe(apart.id);
    await expect(single).toHaveAttribute('data-selected', 'true');
    await showsEvent(embedded, apart);
    await page.keyboard.press('ArrowDown');
    await expect.poll(() => query(page).get('ev')).toBe(first.id);
    await showsEvent(embedded, first);
    await page.keyboard.press('ArrowDown');
    await page.waitForTimeout(500);
    expect(query(page).get('ev')).toBe(first.id);

    // An address naming the group's second clip (a shared link) opens that clip, with its row highlighted; ↑ steps
    // from the row, not from the clip.
    await page.goto(`${fixture.origin}/events?ev=${second.id}`);
    await expect(group).toHaveAttribute('data-selected', 'true', { timeout: 20_000 });
    await showsEvent(embedded, second);
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowUp');
    await expect.poll(() => query(page).get('ev')).toBe(apart.id);
    expect(errors).toEqual([]);
  });

  test('notification links: ?incident= opens that clip with its group highlighted, and the address becomes ?ev=', async ({ context, page }) => {
    const errors = await open(context, page);
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"]`);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    // The link the server sends (crates/sw-rules/src/notify.rs), for the group's later clip.
    await page.goto(`${fixture.origin}/events?incident=${second.id}`);
    await expect(group).toHaveAttribute('data-selected', 'true', { timeout: 20_000 });
    await showsEvent(embedded, second);
    expect(page.url()).toBe(`${fixture.origin}/events?ev=${second.id}`);
    // Today's event: today's list, with no day in the address.
    await expect(page.locator(`[data-events-browser] [data-event-row="${apart.id}"]`)).toBeVisible();

    // The camera view takes it too.
    await page.goto(`${fixture.origin}/camera/${camera}?incident=${second.id}&panel=1&events=1`);
    const screen = page.locator('[data-camera-screen]');
    await showsEvent(screen, second);
    await expect(page.locator(`[data-events-list] [data-event-row="${first.id}"]`)).toHaveAttribute('aria-pressed', 'true');
    expect(query(page).get('incident')).toBeNull();
    expect(query(page).get('ev')).toBe(second.id);
    expect(errors).toEqual([]);
  });

  test('notification links on a phone: the highlighted row opens the named clip, until another row is picked', async ({ context, page }) => {
    const errors = await open(context, page);
    await page.setViewportSize({ width: 390, height: 844 });
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"]`);
    const single = page.locator(`[data-events-browser] [data-event-row="${apart.id}"]`);
    const screen = page.locator('[data-camera-screen]');
    await page.goto(`${fixture.origin}/events?incident=${second.id}`);
    await expect(group).toHaveAttribute('data-selected', 'true', { timeout: 20_000 });
    // No player beside the list on a phone: the row opens the camera view, at the clip the notification named.
    await group.click();
    await expect.poll(() => new URL(page.url()).pathname).toBe(`/camera/${camera}`);
    expect(query(page).get('ev')).toBe(second.id);
    await showsEvent(screen, second);

    // Back on the list, the address still names the linked clip.
    await page.goBack();
    await expect(single).toBeVisible({ timeout: 20_000 });
    expect(query(page).get('ev')).toBe(second.id);
    // Another row is picked: it opens at its first clip, and the link no longer counts.
    await single.click();
    await expect.poll(() => query(page).get('ev')).toBe(apart.id);
    await showsEvent(screen, apart);
    await page.goBack();
    await expect(group).toBeVisible({ timeout: 20_000 });
    expect(new URL(page.url()).pathname).toBe('/events');
    expect(query(page).get('ev')).toBeNull();
    await group.click();
    await expect.poll(() => query(page).get('ev')).toBe(first.id);
    await showsEvent(screen, first);
    expect(errors).toEqual([]);
  });

  test('notification links: an earlier day\'s incident opens on its day', async ({ context, page }) => {
    const errors = await open(context, page);
    // The page's clock a day ahead of the server's (the time it reads from /info), so the clips are yesterday's.
    await page.route('**/v0/info', async (route) => {
      const response = await route.fetch();
      const info = await response.json() as Info;
      await route.fulfill({ response, json: { ...info, now_us: info.now_us + 86_400 * S } });
    });
    const zone = (await fixture.api<Info>('GET', '/info')).value.timezone;
    const day = new Intl.DateTimeFormat('en-CA', { timeZone: zone, year: 'numeric', month: '2-digit', day: '2-digit' })
      .format(new Date(second.start_us / 1000));
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"]`);
    await page.goto(`${fixture.origin}/events?incident=${second.id}`);
    await expect.poll(() => query(page).get('days'), { timeout: 20_000 }).toBe(day);
    expect(query(page).get('ev')).toBe(second.id);
    expect(query(page).get('incident')).toBeNull();
    await expect(group).toHaveAttribute('data-selected', 'true', { timeout: 20_000 });
    await expect.poll(() => browserRows(page).evaluateAll((els) => els.map((e) => e.getAttribute('data-event-row'))))
      .toEqual([apart.id, first.id]);
    await expect(page.locator('[data-events-player] [data-camera-screen]')).toHaveAttribute('data-selected-event', second.id);
    expect(errors).toEqual([]);
  });

  test('camera view: a grouped row shows its clips, opens at its first clip, and ↑ ↓ step by row', async ({ context, page }) => {
    const errors = await open(context, page);
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
    const list = page.locator('[data-events-list]');
    await expect.poll(() => list.locator('[data-event-row]').evaluateAll((els) => els.map((e) => e.getAttribute('data-event-row'))), { timeout: 20_000 })
      .toEqual([apart.id, first.id]);
    const group = list.locator(`[data-event-row="${first.id}"]`);
    await expect(group.locator('[data-row-clips]')).toHaveText('4 clips');
    await expect(list.locator('.sec-count').first()).toHaveText('5 events');

    const screen = page.locator('[data-camera-screen]');
    await group.click();
    await expect(group).toHaveAttribute('aria-pressed', 'true');
    await showsEvent(screen, first);

    await page.locator('main[data-screen]').focus();
    await page.keyboard.press('ArrowUp');
    await expect(screen).toHaveAttribute('data-selected-event', apart.id);
    await expect(list.locator(`[data-event-row="${apart.id}"]`)).toHaveAttribute('aria-pressed', 'true');
    await page.keyboard.press('ArrowDown');
    await expect(screen).toHaveAttribute('data-selected-event', first.id);
    await expect(group).toHaveAttribute('aria-pressed', 'true');
    await showsEvent(screen, first);
    expect(errors).toEqual([]);
  });

  /** The camera's view as the page reports it. */
  const viewOf = (screen: Locator) => screen.evaluate((el) => {
    const start = Number(el.getAttribute('data-view-start-us'));
    const span = Number(el.getAttribute('data-view-span-us'));
    return { start, end: start + span, span, playhead: Number(el.getAttribute('data-playhead-us')) };
  });
  const FIVE_MIN_US = 5 * 60 * S;

  test('timeline: the 122-second group opened in a five-minute view fits whole, from its row and from a link to a later clip', async ({ context, page }) => {
    const errors = await open(context, page);
    const screen = page.locator('[data-camera-screen]');
    const group = page.locator(`[data-events-list] [data-event-row="${first.id}"]`);
    const zoomToFiveMinutes = async () => {
      await page.locator('[data-zoom-slider]').focus();
      await page.keyboard.press('End');
      await expect(screen).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));
    };

    // From the row: the playhead at the first clip's start, and the view widened so the last clip's end is on it.
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
    await expect(group).toBeVisible({ timeout: 20_000 });
    await zoomToFiveMinutes();
    await group.click();
    await expect(screen).toHaveAttribute('data-selected-event', first.id);
    await expect.poll(async () => (await viewOf(screen)).span, { timeout: 5_000 }).toBeGreaterThan(FIVE_MIN_US);
    let view = await viewOf(screen);
    expect(view.start).toBeLessThanOrEqual(groupStartUs);
    expect(view.end).toBeGreaterThan(groupEndUs);
    await showsEvent(screen, first);

    // From a link to the second clip (a notification, or a phone's row): it opens on that clip's own bounds, then its
    // row in the list widens the view around the playhead, with no second seek.
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    await page.route(`**/v0/incidents/${second.id}`, async (route) => {
      await held;
      await route.fallback();
    });
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${second.id}&panel=1&events=1`);
    await expect(group).toBeVisible({ timeout: 20_000 });
    await zoomToFiveMinutes();
    const seeksBefore = await seeksSent(page);
    release();
    await expect(screen).toHaveAttribute('data-selected-event', second.id, { timeout: 20_000 });
    await expect.poll(async () => (await viewOf(screen)).span, { timeout: 5_000 }).toBeGreaterThan(FIVE_MIN_US);
    view = await viewOf(screen);
    expect(view.start).toBeLessThanOrEqual(groupStartUs);
    expect(view.end).toBeGreaterThan(groupEndUs);
    await showsEvent(screen, second);
    await page.waitForTimeout(1_000);
    expect(await seeksSent(page) - seeksBefore).toBe(1);
    expect(errors).toEqual([]);
  });

  /** Holds back the camera list's and the track's incident pages (`GET /v0/incidents?…`) until the returned function is called. */
  async function holdIncidentPages(page: Page): Promise<() => void> {
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    await page.route((url) => url.pathname === '/v0/incidents', async (route) => {
      await held;
      await route.fallback();
    });
    return release;
  }

  test('timeline: a group learned after the person zoomed leaves their view alone', async ({ context, page }) => {
    const errors = await open(context, page);
    const screen = page.locator('[data-camera-screen]');
    const releasePages = await holdIncidentPages(page);
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${second.id}&panel=1&events=1`);
    await showsEvent(screen, second);
    // The person zooms while the list is still on its way, to a scale the group wouldn't fit.
    await expect(screen).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));
    await page.waitForTimeout(500);
    await page.locator('[data-zoom-out]').click();
    await expect(screen).toHaveAttribute('data-view-span-us', String(1.6 * FIVE_MIN_US));
    releasePages();
    await expect(page.locator(`[data-events-list] [data-event-row="${first.id}"]`)).toBeVisible({ timeout: 20_000 });
    await page.waitForTimeout(1_000);
    await expect(screen).toHaveAttribute('data-view-span-us', String(1.6 * FIVE_MIN_US));
    expect(errors).toEqual([]);
  });

  test('timeline: a group learned during a drag of the track does not end the drag, which commits where it was let go', async ({ context, page }) => {
    const errors = await open(context, page);
    const screen = page.locator('[data-camera-screen]');
    const releasePages = await holdIncidentPages(page);
    // A five-minute view the opening owns: zoomed while the link's incident is still being asked for.
    let releaseLookup!: () => void;
    const lookupHeld = new Promise<void>((resolve) => { releaseLookup = resolve; });
    await page.route(`**/v0/incidents/${second.id}`, async (route) => {
      await lookupHeld;
      await route.fallback();
    });
    await page.goto(`${fixture.origin}/camera/${camera}?ev=${second.id}&panel=1&events=1`);
    await page.locator('[data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(screen).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));
    releaseLookup();
    await showsEvent(screen, second);
    await expect(screen).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));

    // Drag the track 120 px left (later in time, where there is footage) from away from the playhead's knob; the
    // group's bounds arrive while the pointer is still down.
    const track = page.locator('[data-camera-dock] .sw-gestures');
    const box = (await track.boundingBox())!;
    const x = box.x + box.width * 0.5;
    const y = box.y + box.height / 2;
    const dx = -120;
    await page.mouse.move(x, y);
    await page.mouse.down();
    const before = await viewOf(screen);
    await page.mouse.move(x + dx / 2, y, { steps: 6 });
    await page.mouse.move(x + dx, y, { steps: 6 });
    releasePages();
    await expect(page.locator(`[data-events-list] [data-event-row="${first.id}"]`)).toBeVisible({ timeout: 20_000 });
    await page.waitForTimeout(500);
    await expect(screen).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));
    await page.mouse.up();
    // Committed where it was let go: the playhead moved on by the drag, and the screen seeks there.
    const expectedUs = before.playhead - (dx / box.width) * FIVE_MIN_US;
    const after = await viewOf(screen);
    expect(after.span).toBe(FIVE_MIN_US);
    expect(Math.abs(after.playhead - expectedUs)).toBeLessThan(3 * S);
    await expect.poll(async () => Number(await screen.getAttribute('data-picture-us')), { timeout: 20_000 })
      .toBeGreaterThan(second.start_us + 20 * S);
    expect(errors).toEqual([]);
  });

  test('events browser: a mark picked in the player selects its incident, highlights its row and writes the address, without seeking again', async ({ context, page }) => {
    const errors = await open(context, page);
    await page.goto(`${fixture.origin}/events`);
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"]`);
    const single = page.locator(`[data-events-browser] [data-event-row="${apart.id}"]`);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    await single.click({ timeout: 20_000 });
    await expect(single).toHaveAttribute('data-selected', 'true');
    await showsEvent(embedded, apart);
    // Five minutes, so the group's marks lie apart to the left of the playhead.
    await page.locator('[data-events-player] [data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(embedded).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));
    const seeksBefore = await seeksSent(page);

    // The group's last clip's mark.
    const track = page.locator('[data-events-player] [data-camera-dock] .sw-gestures');
    const box = (await track.boundingBox())!;
    const view = await viewOf(embedded);
    const markX = box.x + (((fourth.start_us + fourth.end_us!) / 2 - view.start) / view.span) * box.width;
    await page.mouse.move(markX, box.y + box.height / 2);
    await expect(track).toHaveAttribute('data-over-event', 'true');
    await page.mouse.click(markX, box.y + box.height / 2);

    await expect(embedded).toHaveAttribute('data-selected-event', fourth.id);
    await expect.poll(() => query(page).get('ev')).toBe(fourth.id);
    await expect(group).toHaveAttribute('data-selected', 'true');
    await expect(single).toHaveAttribute('data-selected', 'false');
    await showsEvent(embedded, fourth);
    // One seek, the player's own: the browser did not open it again.
    await page.waitForTimeout(1_000);
    expect(await seeksSent(page) - seeksBefore).toBe(1);
    // ↑ starts from the row now selected.
    await page.locator('[data-events-scroll]').focus();
    await page.keyboard.press('ArrowUp');
    await expect.poll(() => query(page).get('ev')).toBe(apart.id);
    expect(errors).toEqual([]);
  });

  test('events browser: a newer mark pick wins over one still being asked for, and a pick that is gone shows the missing state', async ({ context, page }) => {
    const errors = await open(context, page);
    // The browser's own list pages (no `cameras`; the player's track asks with its camera) leave out the group's last
    // clip, so its mark on the player's track is an incident the list does not hold.
    await page.route((url) => url.pathname === '/v0/incidents' && !url.searchParams.has('cameras'), async (route) => {
      const response = await route.fetch();
      const body = await response.json() as IncidentPage;
      await route.fulfill({ response, json: { ...body, items: body.items.filter((item) => item.id !== fourth.id) } });
    });
    await page.goto(`${fixture.origin}/events`);
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"]`);
    const embedded = page.locator('[data-events-player] [data-camera-screen]');
    const track = page.locator('[data-events-player] [data-camera-dock] .sw-gestures');
    await expect(group).toHaveAttribute('data-clips', '3', { timeout: 20_000 });
    await group.click();
    await showsEvent(embedded, first);
    await page.locator('[data-events-player] [data-zoom-slider]').focus();
    await page.keyboard.press('End');
    await expect(embedded).toHaveAttribute('data-view-span-us', String(FIVE_MIN_US));
    // `opens`: the player stays on the pick (a pick whose lookup fails at once replaces the player with its missing state).
    const clickMark = async (item: IncidentItem, opens = true) => {
      // The track eases to an event that opens.
      await page.waitForTimeout(500);
      const box = (await track.boundingBox())!;
      const view = await viewOf(embedded);
      const x = box.x + (((item.start_us + item.end_us!) / 2 - view.start) / view.span) * box.width;
      await page.mouse.move(x, box.y + box.height / 2);
      await expect(track).toHaveAttribute('data-over-event', 'true');
      await page.mouse.click(x, box.y + box.height / 2);
      if (opens) await expect(embedded).toHaveAttribute('data-selected-event', item.id);
    };

    // A: a listed clip's mark.
    await clickMark(third);
    await expect.poll(() => query(page).get('ev')).toBe(third.id);
    // B: the unlisted clip's mark, its lookup held.
    let releaseB!: () => void;
    const heldB = new Promise<void>((resolve) => { releaseB = resolve; });
    await page.route(`**/v0/incidents/${fourth.id}`, async (route) => {
      await heldB;
      await route.fallback();
    });
    await clickMark(fourth);
    await expect.poll(() => query(page).get('ev')).toBe(fourth.id);
    // A again, before B's reply: the address and the highlight follow A, and B's late reply is dropped.
    await clickMark(third);
    await expect.poll(() => query(page).get('ev')).toBe(third.id);
    const replyB = page.waitForResponse((response) => new URL(response.url()).pathname === `/v0/incidents/${fourth.id}`).catch(() => null);
    releaseB();
    await Promise.race([replyB, page.waitForTimeout(3_000)]);
    await page.waitForTimeout(500);
    expect(query(page).get('ev')).toBe(third.id);
    await expect(group).toHaveAttribute('data-selected', 'true');
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'playing');
    await expect(embedded).toHaveAttribute('data-selected-event', third.id);

    // B again, gone this time: the player's missing state, for that pick.
    await page.unroute(`**/v0/incidents/${fourth.id}`);
    await page.route(`**/v0/incidents/${fourth.id}`, (route) =>
      route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ code: 'not_found', message: 'No such incident.' }) }));
    await clickMark(fourth, false);
    await expect(page.locator('[data-events-player]')).toHaveAttribute('data-events-player', 'missing');
    expect(query(page).get('ev')).toBe(fourth.id);
    expect(errors).toEqual([]);
  });

  test('thumbnails ask for the subject crop at a stored crop width when there is one, and the whole picture when not', async ({ context, page }) => {
    const errors = await open(context, page);
    const asked: URL[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname.startsWith('/v0/snapshots/')) asked.push(url);
    });
    await page.goto(`${fixture.origin}/events`);
    const group = page.locator(`[data-events-browser] [data-event-row="${first.id}"] [data-thumb]`);
    const single = page.locator(`[data-events-browser] [data-event-row="${apart.id}"] [data-thumb]`);
    await expect(group).toHaveAttribute('data-thumb', 'shown', { timeout: 20_000 });
    await expect(single).toHaveAttribute('data-thumb', 'shown', { timeout: 20_000 });

    // The group's thumbnail is one of its clips' crops (all are people with crops: the longest activity, then the
    // earliest), asked for with crop=subject at one of that crop's stored widths.
    const groupSnapshot = (await group.getAttribute('data-thumb-snapshot'))!;
    const owner = [first, second, third, fourth].find((item) => item.snapshot!.id === groupSnapshot)!;
    expect(owner).toBeDefined();
    const cropWidth = storedWidth(owner.snapshot!.subject!.widths);
    await expect(group).toHaveAttribute('data-thumb-crop', 'subject');
    await expect(group).toHaveAttribute('data-thumb-width', String(cropWidth));
    const forGroup = asked.filter((url) => url.pathname === `/v0/snapshots/${groupSnapshot}`);
    expect(forGroup.map((url) => [url.searchParams.get('crop'), url.searchParams.get('width')])).toEqual([['subject', String(cropWidth)]]);
    expect(owner.snapshot!.subject!.widths).toContain(cropWidth);

    // The large walk has no crop: the whole picture, with no crop asked for.
    const wholeWidth = storedWidth(apart.snapshot!.widths);
    await expect(single).toHaveAttribute('data-thumb-snapshot', apart.snapshot!.id);
    await expect(single).toHaveAttribute('data-thumb-crop', '');
    const forSingle = asked.filter((url) => url.pathname === `/v0/snapshots/${apart.snapshot!.id}`);
    expect(forSingle.map((url) => [url.searchParams.has('crop'), url.searchParams.get('width')])).toEqual([[false, String(wholeWidth)]]);
    expect(errors).toEqual([]);
  });

  test('camera list: a subject crop the server no longer has falls back to the whole picture in the row', async ({ context, page }) => {
    const errors = await open(context, page);
    const asked: URL[] = [];
    page.on('request', (request) => {
      const url = new URL(request.url());
      if (url.pathname.startsWith('/v0/snapshots/')) asked.push(url);
    });
    // Every crop is gone (a snapshot pruned of its crop, or a server that stopped keeping them): 404 for crop=subject.
    await page.route((url) => url.pathname.startsWith('/v0/snapshots/') && url.searchParams.get('crop') === 'subject', (route) =>
      route.fulfill({ status: 404, contentType: 'application/json', body: JSON.stringify({ code: 'not_found', message: 'No such crop.' }) }));
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
    const thumb = page.locator(`[data-events-list] [data-event-row="${first.id}"] [data-thumb]`);
    await expect(thumb).toHaveAttribute('data-thumb', 'shown', { timeout: 20_000 });
    await expect(thumb).toHaveAttribute('data-thumb-crop', '');
    const snapshotId = (await thumb.getAttribute('data-thumb-snapshot'))!;
    const owner = [first, second, third, fourth].find((item) => item.snapshot!.id === snapshotId)!;
    expect(owner).toBeDefined();
    const wholeWidth = storedWidth(owner.snapshot!.widths);
    await expect(thumb).toHaveAttribute('data-thumb-width', String(wholeWidth));
    // The crop at its stored width first, refused; then the whole picture at its own, once.
    const forRow = asked.filter((url) => url.pathname === `/v0/snapshots/${snapshotId}`);
    expect(forRow.map((url) => [url.searchParams.get('crop'), url.searchParams.get('width')]))
      .toEqual([['subject', String(storedWidth(owner.snapshot!.subject!.widths))], [null, String(wholeWidth)]]);
    expect(errors).toEqual([]);
  });
});
