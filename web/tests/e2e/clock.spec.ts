import { expect, test, type BrowserContext, type Cookie, type Page, type WebSocketRoute } from '@playwright/test';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import type { IncidentPage, Info, Item_for_Camera, Item_for_NotificationChannel, Item_for_NotificationRule, Item_for_Viewing, ServerSettings, Viewing } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The time format in Chrome and WebKit, against the
// loopback fixture server with the fake detector: set in Settings → Server, it is on the server, and an open grid,
// camera timeline and events list write their times the new way at once, without a reload, and back. The browser's own
// locale has no say: these run in a 12-hour locale. Every context goes through useLoopbackApp before its first page, so
// nothing outside 127.0.0.1 is contacted. With SW_CLOCK_SHOTS set to a folder, it leaves pictures of each there.
test.use({ locale: 'en-US' });

const S = 1_000_000;
const TIME = { '24h': /^\d\d:\d\d:\d\d$/, '12h': /^\d{1,2}:\d\d:\d\d\s[AP]M$/ } as const;
type Format = keyof typeof TIME;

test.describe('the time format (CLOCK)', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let camera: string;
  let zone: string;
  let startUs: number;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    camera = fixture.cameras[0].id;
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${camera}`);
    const main = [
      ...current.value.value.settings.main.filter((s) => s.key !== 'pre_roll_us' && s.key !== 'post_roll_us'),
      { key: 'pre_roll_us', value: 2 * S }, { key: 'post_roll_us', value: 3 * S },
    ];
    await fixture.api('PUT', `/cameras/${camera}`, { ...current.value.value, settings: { main, sub: current.value.value.settings.sub } },
      { 'If-Match': current.etag ?? '' });
    const info = (await fixture.api<Info>('GET', '/info')).value;
    zone = info.timezone;
    const from = info.now_us + 3 * S;
    await fixture.scriptAnalysis([{ from_us: from, to_us: from + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3], confidence: 0.9 }]);
    const ended = async () => (await fixture.api<IncidentPage>('GET', '/incidents?kinds=object&order=desc&limit=5')).value.items.filter((item) => item.end_us != null);
    await expect.poll(async () => (await ended()).length, { timeout: 120_000, message: 'a closed person incident' }).toBeGreaterThanOrEqual(1);
    await fixture.scriptAnalysis([]);
    startUs = (await ended())[0].start_us;
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  test.beforeEach(async () => { await setViewing({ time_format: '24h' }); });

  /** Changes Viewing through the API, as another admin's device would. */
  async function setViewing(change: Partial<Viewing>) {
    const current = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...current.value.value, ...change }, { 'If-Match': current.etag ?? '' });
  }
  const stored = async () => (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.time_format;

  /** The time of day of `us` in the server's zone, as the page should write it. */
  function written(us: number, format: Format, seconds = false): string {
    return new Intl.DateTimeFormat('en-US', {
      timeZone: zone, minute: '2-digit', ...(seconds ? { second: '2-digit' } : {}),
      ...(format === '12h' ? { hour: 'numeric', hourCycle: 'h12' } : { hour: '2-digit', hourCycle: 'h23' }),
    }).format(us / 1000).replace(/\s/g, ' ');
  }

  async function open(context: BrowserContext, page: Page, viewport = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(viewport);
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    return () => expect(errors).toEqual([]);
  }
  const mark = (page: Page) => page.evaluate(() => { (window as Window & { __same?: boolean }).__same = true; });
  const same = (page: Page) => page.evaluate(() => (window as Window & { __same?: boolean }).__same === true);
  async function shoot(page: Page, name: string) {
    if (process.env.SW_CLOCK_SHOTS) await page.screenshot({ path: join(process.env.SW_CLOCK_SHOTS, `${name}.png`) });
  }

  test('is 24-hour until it is set on Settings → Server, which saves it and leaves the rest of Viewing alone', async ({ context, page }, info) => {
    const done = await open(context, page);
    await setViewing({ labels: 'class_confidence' });
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    const row = page.locator('[data-settings-row="time-format"]');
    await expect(row.locator('.title')).toHaveText('Time format');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    await expect(radio('24-hour')).toBeChecked();
    await expect(radio('24-hour')).toBeEnabled();
    // Beside Time zone, as the Mac app's Server settings keep it.
    expect(await page.locator('[data-settings-row]').evaluateAll((rows) => rows.map((each) => each.getAttribute('data-settings-row')))).toEqual(
      expect.arrayContaining(['time-zone', 'time-format']));
    await expect(page.locator('[data-settings-row="time-zone"] + [data-settings-row="time-format"]')).toHaveCount(1);
    await shoot(page, `settings-24h-${info.project.name}`);

    await radio('12-hour').click();
    await expect(radio('12-hour')).toBeChecked();
    await expect.poll(stored).toBe('12h');
    expect((await fixture.api<ServerSettings>('GET', '/server-settings')).value.time_format).toBe('12h');
    expect((await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.value.labels).toBe('class_confidence');
    // The keyboard moves it too, and focus draws no ring.
    await radio('12-hour').press('ArrowLeft');
    await expect(radio('24-hour')).toBeFocused();
    expect(await radio('24-hour').evaluate((input) => getComputedStyle(input.closest('label')!).outlineStyle)).toBe('none');
    await expect.poll(stored).toBe('24h');
    // Another admin's change shows here.
    await setViewing({ time_format: '12h' });
    await expect(radio('12-hour')).toBeChecked();
    await shoot(page, `settings-12h-${info.project.name}`);
    await setViewing({ labels: 'class' });
    done();
  });

  test('a change another device made first: nothing to offer when it chose the same, and one button that works when it didn’t', async ({ context, page }) => {
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    const row = page.locator('[data-settings-row="time-format"]');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    await expect(radio('24-hour')).toBeEnabled();
    // The other device's change lands while this one's is on its way, so the server answers 412.
    let before: (() => Promise<void>) | null = () => setViewing({ time_format: '12h' });
    const statuses: number[] = [];
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      await before?.();
      const response = await route.fetch();
      statuses.push(response.status());
      await route.fulfill({ response });
    });
    await radio('12-hour').click();
    await expect.poll(() => statuses).toEqual([412]);
    await expect(radio('12-hour')).toBeChecked();
    await expect(radio('12-hour')).toBeEnabled();
    await page.waitForTimeout(300);
    await expect(row.getByRole('button')).toHaveCount(0);
    await expect(row).not.toContainText('Changed on another device');

    // Another setting changed twice meanwhile: not made, and the button makes it.
    const labels = ['class_confidence', 'class'] as const;
    let at = 0;
    before = () => setViewing({ labels: labels[at++ % 2] });
    await radio('24-hour').click();
    const again = row.getByRole('button', { name: 'Change to 24-Hour' });
    await expect(again).toBeVisible();
    expect(statuses).toEqual([412, 412, 412]);
    before = null;
    await again.click();
    await expect.poll(stored).toBe('24h');
    await expect(again).toHaveCount(0);
    await expect(row).not.toContainText('Changed on another device');
    done();
  });

  test('a refused change whose read fails waits until the server’s setting is known, and sends nothing meanwhile', async ({ context, page }) => {
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    const row = page.locator('[data-settings-row="time-format"]');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    await expect(radio('24-hour')).toBeEnabled();
    const version = (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value.version;
    let puts = 0;
    let refuse = true;
    await page.route('**/v0/viewing', async (route) => {
      const put = route.request().method() === 'PUT';
      if (put) puts++;
      if (!refuse) return route.fallback();
      return route.fulfill(put
        ? { status: 412, json: { code: 'version_mismatch', message: 'The item changed.', current_version: version + 1 } }
        : { status: 503, json: { code: 'unavailable', message: 'Not now.' } });
    });
    await radio('12-hour').click();
    await expect(row).toContainText('The current setting couldn’t be read');
    await expect(radio('12-hour')).toBeDisabled();
    await expect(radio('24-hour')).toBeChecked();
    await expect(row.getByRole('button')).toHaveCount(0);
    expect(puts).toBe(1);
    refuse = false;
    // Read again by itself; then the row takes changes and offers this one.
    await expect(radio('12-hour')).toBeEnabled({ timeout: 8_000 });
    expect(puts).toBe(1);
    await row.getByRole('button', { name: 'Change to 12-Hour' }).click();
    await expect.poll(stored).toBe('12h');
    await expect(row).not.toContainText('Changed on another device');
    done();
  });

  test('a first read that fails is made again until one answers', async ({ context, page }) => {
    const done = await open(context, page);
    let reads = 0;
    await page.route('**/v0/viewing', (route) => (++reads <= 2
      ? route.fulfill({ status: 503, json: { code: 'unavailable', message: 'Not now.' } }) : route.fallback()));
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    const radio = page.locator('[data-settings-row="time-format"]').getByRole('radio', { name: '12-hour', exact: true });
    await expect(radio).toBeDisabled();
    await expect(radio).toBeEnabled({ timeout: 15_000 });
    await radio.click();
    await expect.poll(stored).toBe('12h');
    done();
  });

  test('works when the server answered before the mirror had brought the item', async ({ context, page }) => {
    const done = await open(context, page);
    // The snapshot comes without the Viewing item; the page reads it.
    let stripped = 0;
    const strip = (node: unknown): unknown => {
      if (Array.isArray(node)) return node.filter((each: { kind?: string; resource?: { kind?: string } } | null) => (each?.resource?.kind ?? each?.kind) !== 'viewing' || !++stripped).map(strip);
      if (!node || typeof node !== 'object') return node;
      return Object.fromEntries(Object.entries(node).map(([key, value]) => [key, strip(value)]));
    };
    await page.route('**/v0/snapshot*', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, json: strip(await response.json()) });
    });
    await page.goto(`${fixture.origin}/settings/storage`);
    await expect.poll(() => stripped).toBeGreaterThan(0);
    await page.locator('[data-settings-search] input, input[type="search"]').first().fill('time format');
    await page.locator('[data-search-hit]').filter({ hasText: 'Time format' }).click();
    const row = page.locator('[data-settings-row="time-format"]');
    await expect(row.getByRole('radio', { name: '24-hour', exact: true })).toBeChecked();
    await row.getByRole('radio', { name: '12-hour', exact: true }).click();
    await expect.poll(stored).toBe('12h');
    done();
  });

  test('a read the server refuses, or has nothing for, isn’t made again; a refusal checks access once', async ({ context, page }) => {
    const done = await open(context, page);
    const other = await context.newPage();
    const counts = await Promise.all(([[page, 403, 'forbidden'], [other, 404, 'not_found']] as const).map(async ([each, status, code]) => {
      const seen = { reads: 0, sessions: 0 };
      await each.route('**/v0/viewing', (route) => { seen.reads++; return route.fulfill({ status, json: { code, message: 'No.' } }); });
      each.on('request', (request) => { if (new URL(request.url()).pathname === '/v0/session') seen.sessions++; });
      await each.goto(`${fixture.origin}/settings/server?row=time-format`);
      await expect(each.locator('[data-settings-row="time-zone"]')).toBeVisible();
      await expect.poll(() => seen.reads).toBeGreaterThan(0);
      // Longer than the first two waits, 2 s and 4 s.
      await each.waitForTimeout(6_500);
      return seen;
    }));
    expect(counts.map((each) => each.reads)).toEqual([1, 1]);
    expect(counts[0].sessions - counts[1].sessions).toBe(1);
    // Nothing is offered that couldn't be saved.
    for (const each of [page, other]) await expect(each.locator('[data-settings-row="time-format"] fieldset:not(:disabled)')).toHaveCount(0);
    await other.close();
    done();
  });

  test('a read refused on Viewing or Server is made again on the other page', async ({ context, page }) => {
    const done = await open(context, page);
    const seen: number[] = [];
    let status = 403;
    await page.route('**/v0/viewing', (route) => {
      seen.push(status);
      return status === 200 ? route.fallback() : route.fulfill({ status, json: { code: 'forbidden', message: 'No.' } });
    });
    const link = (id: string) => page.locator(`nav[data-settings-nav] a[data-settings-link="${id}"]`);
    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect.poll(() => seen).toEqual([403]);
    await link('server').click();
    await expect.poll(() => seen).toEqual([403, 403]);
    status = 200;
    await link('viewing').click();
    await expect(page.getByRole('switch', { name: 'Plain motion lights tiles', exact: true })).toBeEnabled();
    expect(seen).toEqual([403, 403, 200]);
    await link('server').click();
    await expect(page.locator('[data-settings-row="time-format"]').getByRole('radio', { name: '12-hour', exact: true })).toBeEnabled();
    expect(seen).toEqual([403, 403, 200]);
    done();
  });

  test('a read from before a newer refusal ends nothing when it answers at last', async ({ context, page }) => {
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    const row = page.locator('[data-settings-row="time-format"]');
    const radio = (name: string) => row.getByRole('radio', { name, exact: true });
    await expect(radio('24-hour')).toBeEnabled();
    const { version } = (await fixture.api<Item_for_Viewing>('GET', '/viewing')).value;
    let refusedAt = version + 1;
    let hold = false;
    let held = 0;
    let letGo!: () => void;
    const late = new Promise<void>((resolve) => { letGo = resolve; });
    await page.route('**/v0/viewing', async (route) => {
      if (route.request().method() === 'PUT') {
        return route.fulfill({ status: 412, json: { code: 'stale_version', message: 'Changed.', current_version: refusedAt } });
      }
      if (!hold) return route.fulfill({ status: 503, json: { code: 'unavailable', message: 'Not now.' } });
      // The one read that takes its time: it is answered with what the server had when it was asked.
      hold = false;
      held++;
      const response = await route.fetch();
      await late;
      return route.fulfill({ response });
    });
    await radio('12-hour').click();
    await expect(row).toContainText('The current setting couldn’t be read');
    hold = true;
    await expect.poll(() => held, { timeout: 5_000 }).toBe(1);
    // The mirror brings the version the refusal named: the row takes changes again, and the change is refused again.
    await setViewing({ labels: 'class_confidence' });
    refusedAt = version + 2;
    await row.getByRole('button', { name: 'Change to 12-Hour' }).click();
    await expect(row).toContainText('The current setting couldn’t be read');
    letGo();
    await page.waitForTimeout(700);
    await expect(row).toContainText('The current setting couldn’t be read');
    await expect(radio('12-hour')).toBeDisabled();
    await expect(row.getByRole('button')).toHaveCount(0);
    await setViewing({ labels: 'class' });
    await expect(radio('12-hour')).toBeEnabled();
    done();
  });

  test('a change without an answer says what the server has once the connection is back', async ({ context, page }) => {
    const done = await open(context, page);
    let blocked = false;
    const sockets: WebSocketRoute[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (blocked) return void ws.close();
      sockets.push(ws);
      ws.connectToServer();
    });
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    const row = page.locator('[data-settings-row="time-format"]');
    await expect(row.getByRole('radio', { name: '24-hour', exact: true })).toBeEnabled();
    let failing = true;
    await page.route('**/v0/viewing', (route) => (failing ? route.abort('connectionreset') : route.fallback()));
    await row.getByRole('radio', { name: '12-hour', exact: true }).click();
    await expect(row).toContainText('Couldn’t confirm the change.');
    await expect(row).not.toContainText('The server now has');
    blocked = true;
    for (const ws of sockets) await ws.close();
    await expect(page.getByRole('button', { name: 'Retry Now' })).toBeVisible({ timeout: 15_000 });
    failing = false;
    blocked = false;
    await page.getByRole('button', { name: 'Retry Now' }).click();
    await expect(row).toContainText('Couldn’t confirm the change. The server now has 24-hour.', { timeout: 15_000 });
    done();
  });

  test('“today” is the server’s, on a device whose clock is a day ahead', async ({ context, page }) => {
    const done = await open(context, page);
    await page.addInitScript(() => {
      const Real = Date;
      const ahead = 86_400_000;
      // @ts-expect-error a clock a day fast
      window.Date = class extends Real {
        constructor(...args: unknown[]) { super(...(args.length ? args : [Real.now() + ahead]) as []); }
        static override now() { return Real.now() + ahead; }
      };
    });
    await page.route('**/v0/notification-deliveries**', (route) => route.fulfill({ json: { items: [{
      sequence: 1, rule_id: 'gone', channel_id: 'gone', incident_id: 'one', phase: 'start', picture: 'none', state: 'delivered',
      attempts: 1, created_us: startUs, finished_us: startUs, status: 200,
    }] } }));
    await page.goto(`${fixture.origin}/settings/notifications`);
    await expect(page.locator('[data-delivery="1"] .help')).toHaveText(new RegExp(`^${written(startUs, '24h')} · `));
    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect(page.locator('[data-viewing-source]')).toHaveText(/^From .*, today at \d\d:\d\d$/, { timeout: 15_000 });
    done();
  });

  test('the grid’s recorded time and the all-cameras timeline follow it at once', async ({ context, page }, info) => {
    const done = await open(context, page);
    await page.addInitScript(() => { (window as Window & { swDiagnostics?: boolean }).swDiagnostics = true; });
    await page.goto(`${fixture.origin}/?t=${startUs}&ov=1`);
    // The timeline's own words: its range, and the hours written along its canvas.
    const range = page.locator('[data-overview-range]');
    const hours = () => page.evaluate(() => ((window as Window & { swOverview?: () => { labels: string[] } }).swOverview?.().labels ?? [])
      .filter((label) => label.includes(':')).map((label) => label.replace(/\s/g, ' ')));
    const allHours = async (format: RegExp) => { const seen = await hours(); return seen.length > 0 && seen.every((label) => format.test(label)); };
    const time = page.locator('[data-grid-state="recorded"] time');
    const clock = async () => (await time.textContent() ?? '').replace(/\s/g, ' ').split(', ').at(-1)!;
    await expect.poll(clock, { timeout: 20_000 }).toMatch(TIME['24h']);
    await expect(range).toHaveText(/ \d\d:\d\d – /);
    await expect.poll(() => allHours(/^\d\d:\d\d$/)).toBe(true);
    await mark(page);
    await shoot(page, `grid-24h-${info.project.name}`);
    await setViewing({ time_format: '12h' });
    await expect.poll(clock).toMatch(TIME['12h']);
    await expect(range).toHaveText(/ \d{1,2}:\d\d\s[AP]M – /);
    await expect.poll(() => allHours(/^\d{1,2}:\d\d [AP]M$/)).toBe(true);
    await shoot(page, `grid-12h-${info.project.name}`);
    await setViewing({ time_format: '24h' });
    await expect.poll(clock).toMatch(TIME['24h']);
    await expect(range).toHaveText(/ \d\d:\d\d – /);
    await expect.poll(() => allHours(/^\d\d:\d\d$/)).toBe(true);
    expect(await same(page)).toBe(true);
    done();
  });

  test('the camera timeline and the camera’s events follow it at once', async ({ context, page }, info) => {
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1&events=1`);
    const time = page.locator('[data-dock-time]');
    const track = page.locator('.sw-track-text');
    const meta = page.locator('[data-event-row] [data-row-time]').first();
    const status = page.locator('[data-dock-time]').locator('xpath=ancestor::*[contains(concat(" ", @class, " "), " status ")][1]');
    await expect(time).toHaveText(TIME['24h'], { timeout: 20_000 });
    await expect(track).toHaveText(/Showing .*\d\d:\d\d.*Playhead at \d\d:\d\d, live/);
    await expect(meta).toContainText(written(startUs, '24h'));
    await mark(page);
    await page.mouse.move(700, 300);
    await shoot(page, `camera-24h-${info.project.name}`);
    await setViewing({ time_format: '12h' });
    await expect(time).toHaveText(TIME['12h']);
    // The track is a canvas: its description is written from the same times, when it is drawn.
    await expect(track).toHaveText(/Showing .*\d{1,2}:\d\d\s[AP]M.*Playhead at \d{1,2}:\d\d\s[AP]M, live/);
    await expect(meta).toContainText(written(startUs, '12h'));
    // The longer time stays inside the space kept for it, so the track doesn't move as it counts.
    const box = (await status.boundingBox())!;
    expect((await time.boundingBox())!.width).toBeLessThanOrEqual(box.width + 0.5);
    await page.mouse.move(700, 310);
    await shoot(page, `camera-12h-${info.project.name}`);
    await setViewing({ time_format: '24h' });
    await expect(time).toHaveText(TIME['24h']);
    await expect(meta).toContainText(written(startUs, '24h'));
    await expect(track).toHaveText(/Playhead at \d\d:\d\d, live/);
    expect(await same(page)).toBe(true);
    done();
  });

  test('the timeline’s preview card has room for the whole time, its seconds and AM or PM', async ({ context, page }, info) => {
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1`);
    await expect(page.locator('[data-dock-time]')).toHaveText(TIME['24h'], { timeout: 20_000 });
    const card = page.locator('.sw-card-layer[data-card-up="true"] .sw-card');
    const time = card.locator('[data-part="time"]');
    const track = (await page.locator('.sw-card-layer').locator('xpath=..').boundingBox())!;
    const widths: number[] = [];
    for (const format of ['24h', '12h'] as const) {
      await setViewing({ time_format: format });
      await expect(page.locator('[data-dock-time]')).toHaveText(TIME[format]);
      await page.mouse.move(track.x + track.width * 0.3, track.y - 200);
      await page.mouse.move(track.x + track.width * 0.3, track.y + track.height / 2);
      await expect(time).toHaveText(TIME[format]);
      await shoot(page, `card-${format}-${info.project.name}`);
      // The widest time there is, whatever the time of day the test runs at.
      const fit = await time.evaluate((el, widest) => {
        const range = document.createRange();
        const copy = el.cloneNode() as HTMLElement;
        copy.textContent = widest;
        el.after(copy);
        range.selectNodeContents(copy);
        const measured = { text: range.getBoundingClientRect().width, box: el.getBoundingClientRect().width };
        copy.remove();
        // The card shows them all: the seconds are seen, not only there.
        return { ...measured, seconds: el.querySelector('.seconds')!.getBoundingClientRect().width };
      }, format === '12h' ? '10:00:00\u00a0AM' : '20:00:00');
      expect(fit.text, format).toBeLessThanOrEqual(fit.box);
      expect(fit.seconds, format).toBeGreaterThan(10);
      widths.push(fit.box);
      const size = (await card.boundingBox())!;
      expect([size.width, size.height]).toEqual([184, 150]);
    }
    // 24-hour times keep the space they had.
    expect(widths[0]).toBe(58);
    done();
  });

  test('the events list follows it at once', async ({ context, page }, info) => {
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/events`);
    const row = page.locator('[data-events-browser] [data-event-row]').first();
    await expect(row).toContainText(written(startUs, '24h'), { timeout: 20_000 });
    await mark(page);
    await setViewing({ time_format: '12h' });
    await expect(row).toContainText(written(startUs, '12h'));
    await expect(row).toHaveAttribute('aria-label', /\d{1,2}:\d\d\s[AP]M/);
    await shoot(page, `events-12h-${info.project.name}`);
    await setViewing({ time_format: '24h' });
    await expect(row).toContainText(written(startUs, '24h'));
    await expect(row).not.toContainText(/[AP]M/);
    expect(await same(page)).toBe(true);
    done();
  });

  test('the longer 12-hour times fit on a phone', async ({ context, page }, info) => {
    const done = await open(context, page, { width: 320, height: 720 });
    await setViewing({ time_format: '12h' });
    const fits = async (where: string) => {
      expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth), where).toBeLessThanOrEqual(0);
      await shoot(page, `phone-${where}-${info.project.name}`);
    };
    await page.goto(`${fixture.origin}/camera/${camera}?panel=1`);
    const time = page.locator('[data-dock-time]');
    await expect(time).toHaveText(TIME['12h'], { timeout: 20_000 });
    expect(await time.evaluate((el) => el.getClientRects().length), 'one line').toBe(1);
    await fits('camera');
    await page.goto(`${fixture.origin}/?t=${startUs}`);
    await expect(page.locator('[data-grid-state="recorded"] time')).toContainText(/[AP]M/, { timeout: 20_000 });
    // The date gives way, never the time and its AM or PM.
    const cut = await page.locator('[data-grid-state="recorded"] time span:not(.grid-day)').evaluate((el) => el.scrollWidth - el.clientWidth + Math.max(0, el.getBoundingClientRect().right - el.closest('[data-grid-state]')!.getBoundingClientRect().right));
    expect(cut, 'the whole time').toBeLessThanOrEqual(1);
    await fits('grid');
    await page.goto(`${fixture.origin}/settings/server?row=time-format`);
    await expect(page.locator('[data-settings-row="time-format"]').getByRole('radio', { name: '12-hour' })).toBeChecked();
    await fits('settings');
    done();
  });

  test('a notification rule’s times are written and typed in it', async ({ context, page }, info) => {
    test.setTimeout(40_000);
    const channel = '00000000-0000-4000-8000-00000000c10c';
    await fixture.api<Item_for_NotificationChannel>('PUT', `/notification-channels/${channel}`,
      { name: 'Phone', type: 'ntfy', settings: { server: 'http://127.0.0.1:9/', topic: 'clock' } }, { 'If-None-Match': '*' });
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await page.locator('[data-rule-new]').click();
    await page.getByRole('switch', { name: 'Only at certain times', exact: true }).check();
    const from = page.locator('[data-time="from"]');
    await expect(from).toHaveValue('22:00');
    await setViewing({ time_format: '12h' });
    await expect(from).toHaveValue(/^10:00\sPM$/);
    await expect(page.locator('[data-rule-zone]')).toContainText(/10:00\sPM – 6:00\sAM/);
    await from.fill('9:30 pm');
    await from.blur();
    await expect(from).toHaveValue(/^9:30\sPM$/);
    // Not a time: it stays as typed, says so, and nothing can be saved until it is one.
    await page.locator('[data-rule-name]').fill('Evenings');
    await page.getByRole('button', { name: /^To/ }).click();
    await page.getByRole('checkbox', { name: 'Phone' }).check();
    const save = page.locator('[data-rule-save]');
    const problem = page.locator('[data-rule-problem]');
    await expect(save).toBeEnabled();
    let puts = 0;
    page.on('request', (request) => { if (request.method() === 'PUT' && request.url().includes('/notification-rules/')) puts++; });
    await from.fill('9:30 pn');
    await save.click({ noWaitAfter: true });
    await expect(problem).toHaveText(/^“9:30 pn” isn’t a time\. Type one like 22:30 or 10:30\sPM\.$/);
    await expect(from).toHaveValue('9:30 pn');
    await expect(from).toHaveAttribute('aria-invalid', 'true');
    await expect(save).toBeDisabled();
    expect(puts).toBe(0);
    await shoot(page, `rule-invalid-${info.project.name}`);
    // A change of format leaves it as typed too.
    await setViewing({ time_format: '24h' });
    await expect(page.locator('[data-rule-zone]')).toContainText('21:30 – 06:00');
    await expect(from).toHaveValue('9:30 pn');
    await setViewing({ time_format: '12h' });
    // Enter takes a time, and the message goes.
    await from.fill('8:45 pm');
    await from.press('Enter');
    await expect(from).toHaveValue(/^8:45\sPM$/);
    await expect(page.locator('[data-rule-zone]')).toContainText(/8:45\sPM – 6:00\sAM/);
    await expect(problem).toHaveCount(0);
    await expect(save).toBeEnabled();
    // Enter says when it isn’t one, too.
    await from.fill('late');
    await from.press('Enter');
    await expect(problem).toContainText('“late” isn’t a time.');
    await from.fill('9:30 pm');
    await from.blur();
    await expect(problem).toHaveCount(0);
    await shoot(page, `rule-12h-${info.project.name}`);
    await setViewing({ time_format: '24h' });
    await expect(from).toHaveValue('21:30');
    done();
  });

  test('a time being typed in a rule is kept as it is, counts as a change, and goes with a switch of At', async ({ context, page }) => {
    const channel = '00000000-0000-4000-8000-00000000c10d';
    const id = randomUUID();
    await fixture.api('PUT', `/notification-channels/${channel}`,
      { name: 'Hall', type: 'ntfy', settings: { server: 'http://127.0.0.1:9/', topic: 'clock' } }, { 'If-None-Match': '*' });
    await fixture.api<Item_for_NotificationRule>('PUT', `/notification-rules/${id}`, {
      name: 'Daytime', enabled: true, channel_ids: [channel], cameras: [], classes: [], zones: [], kinds: ['motion'], cooldown_us: 0,
      schedule: { zone, intervals: ['mon', 'tue'].map((day) => ({ day, start_minute: 480, end_minute: 1_080 })) },
    }, { 'If-None-Match': '*' });
    const done = await open(context, page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    const sheet = page.locator('[data-settings-dialog="rule"]');
    const from = sheet.locator('[data-time="from"]');
    const problem = sheet.locator('[data-rule-problem]');
    const leaving = sheet.locator('[data-rule-leaving]');
    const openRule = async () => {
      await page.locator(`[data-rule="${id}"] [data-rule-open]`).click();
      await expect(from).toHaveValue('08:00');
    };
    await openRule();
    // Typed and not left yet: Escape asks before it is lost, and Keep Editing keeps it.
    await from.fill('9:30');
    await from.press('Escape');
    await expect(leaving).toBeVisible();
    await leaving.getByRole('button', { name: 'Keep Editing' }).click();
    await sheet.locator('[data-rule-cancel]').click();
    await leaving.locator('[data-discard]').click();
    await expect(sheet).toHaveCount(0);

    // Corrected after it was said not to be a time, and not left: the same.
    await openRule();
    await from.fill('9:30 pn');
    await from.blur();
    await expect(problem).toContainText('“9:30 pn” isn’t a time.');
    await from.fill('9:30 pm');
    await expect(problem).toHaveCount(0);
    await from.press('Escape');
    await expect(leaving).toBeVisible();
    await leaving.locator('[data-discard]').click();

    // The time it has already, written another way, is no change.
    await openRule();
    await from.fill('8:00 am');
    await from.press('Escape');
    await expect(sheet).toHaveCount(0);

    // Another device changes the format while a time is being typed: the text stays, and nothing is said about it yet.
    await openRule();
    await from.fill('');
    await from.pressSequentially('1:');
    await setViewing({ time_format: '12h' });
    await expect(sheet.locator('[data-time="to"]')).toHaveValue(/^6:00\sPM$/);
    await expect(from).toHaveValue('1:');
    await expect(problem).toHaveCount(0);
    await from.pressSequentially('15 pm');
    await from.press('Enter');
    await expect(from).toHaveValue(/^1:15\sPM$/);

    // What isn't a time goes when the times are switched off and on again: the times are the rule's again, and it can be saved.
    await from.fill('late');
    await from.blur();
    await expect(sheet.locator('[data-rule-save]')).toBeDisabled();
    await sheet.getByRole('switch', { name: 'Only at certain times', exact: true }).uncheck();
    await expect(problem).toHaveCount(0);
    await sheet.getByRole('switch', { name: 'Only at certain times', exact: true }).check();
    await expect(from).toHaveValue(/^1:15\sPM$/);
    await expect(problem).toHaveCount(0);
    await expect(sheet.locator('[data-rule-save]')).toBeEnabled();

    // Save pressed without the field being left, as VoiceOver does: what is typed is checked, and then saved.
    let puts = 0;
    page.on('request', (request) => { if (request.method() === 'PUT' && request.url().includes('/notification-rules/')) puts++; });
    const press = () => sheet.locator('[data-rule-save]').evaluate((button: HTMLButtonElement) => button.click());
    await from.fill('9:30 pn');
    await press();
    await expect(problem).toContainText('“9:30 pn” isn’t a time.');
    await expect(from).toBeFocused();
    expect(puts).toBe(0);
    await from.fill('9:45 am');
    await sheet.locator('[data-time="to"]').evaluate((input: HTMLInputElement) => { input.value = '7 pm'; input.dispatchEvent(new Event('input', { bubbles: true })); });
    await press();
    await expect(sheet).toHaveCount(0);
    expect(puts).toBe(1);
    const saved = (await fixture.api<Item_for_NotificationRule>('GET', `/notification-rules/${id}`)).value.value;
    expect(saved.schedule?.intervals.map((each) => [each.start_minute, each.end_minute])).toEqual([[585, 1_140], [585, 1_140]]);
    // The only change, typed and not left: saved too, not taken for no change.
    await page.locator(`[data-rule="${id}"] [data-rule-open]`).click();
    await expect(from).toHaveValue(/^9:45\sAM$/);
    await from.fill('10:00');
    await press();
    await expect(sheet).toHaveCount(0);
    await expect.poll(async () => (await fixture.api<Item_for_NotificationRule>('GET', `/notification-rules/${id}`)).value.value.schedule?.intervals[0].start_minute).toBe(600);
    done();
  });
});
