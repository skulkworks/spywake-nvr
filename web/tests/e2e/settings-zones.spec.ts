import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import { randomUUID } from 'node:crypto';
import { expect, test, type BrowserContext, type Cookie, type Page, type Request, type WebSocketRoute } from '@playwright/test';
import type { Item_for_CameraAnalysis, Item_for_Mask, Item_for_Zone, Point, PutMask, PutZone } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';
import { CAMERA_PICTURE, expectSampleStills, routeSampleStills, standInPicture } from './sample-stills';

// The zones and masks editor, in Chrome and WebKit, against the
// fixture server built with its test hooks. Every context goes through useLoopbackApp before its first page, so
// nothing outside 127.0.0.1 is contacted, and every camera picture the page asks for is answered with a generated still
// (a drawn yard), so no camera's picture is ever shown, saved or attached. Assertions read attributes, text, the
// requests the page sends and the server's answers. The screenshots are taken only with SW_ZONES_SHOTS=1,
// over the illustrated sample yard (sample-stills.ts) instead.

type TestWindow = Window & { __cspViolations?: string[] };

/**
 * Content-policy violations, `<style>` elements, page errors and console errors (none expected unless `allowed`).
 * `whileShooting` are console errors allowed only inside `shoot()`, the time a screenshot is taken, and nowhere else.
 */
async function watch(page: Page, allowed: readonly RegExp[] = [], whileShooting: readonly RegExp[] = []) {
  let shooting = false;
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as TestWindow).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() !== 'error' || allowed.some((pattern) => pattern.test(text))) return;
    if (shooting && whileShooting.some((pattern) => pattern.test(text))) return;
    errors.push(`console: ${text} (${message.location().url})`);
  });
  const check = async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0 });
    expect(errors, where).toEqual([]);
  };
  return Object.assign(check, {
    /** Runs `take` (a screenshot) with the `whileShooting` console errors allowed; a page round trip after it lets its console messages in first. */
    async shoot<T>(take: () => Promise<T>): Promise<T> {
      shooting = true;
      try {
        const result = await take();
        await page.evaluate(() => 0);
        return result;
      } finally {
        shooting = false;
      }
    },
  });
}
type Policy = Awaited<ReturnType<typeof watch>>;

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

/** The event socket, with a switch to drop it (and refuse it) and one to let it back: the page reconnects. */
async function droppableSocket(page: Page) {
  let blocked = false;
  let held = false;
  const sockets: WebSocketRoute[] = [];
  await page.routeWebSocket(/\/v0\/events/, (ws) => {
    if (blocked) {
      ws.close();
      return;
    }
    sockets.push(ws);
    const server = ws.connectToServer();
    server.onMessage((message) => { if (!held) ws.send(message); });
  });
  return {
    holdUntilReconnect() { held = true; },
    async drop() {
      blocked = true;
      for (const ws of sockets.splice(0)) await ws.close();
    },
    restore() { blocked = false; held = false; },
  };
}

/** A generated PNG of `width` × `height`, each pixel's colour from where it is (u, v in [0, 1)). */
function png(width: number, height: number, colour: (u: number, v: number) => [number, number, number]) {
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
  header[9] = 2; // RGB
  const raw = Buffer.alloc((width * 3 + 1) * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const rgb = colour(x / width, y / height);
      const at = y * (width * 3 + 1) + 1 + x * 3;
      raw[at] = rgb[0];
      raw[at + 1] = rgb[1];
      raw[at + 2] = rgb[2];
    }
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

/** A generated still (16:9): a drawn yard with a sky, a lawn, a drive and two trees. Never a camera's picture. */
function yardStill(width = 640, height = 360) {
  const trees = [{ x: 0.14, y: 0.3, r: 0.11 }, { x: 0.86, y: 0.26, r: 0.13 }];
  return png(width, height, (u, v) => {
    let rgb: [number, number, number];
    const horizon = 0.38;
    if (v < horizon) rgb = [96 + 40 * v, 110 + 40 * v, 128 + 30 * v];
    else rgb = [70 + 20 * (v - horizon), 84 + 20 * (v - horizon), 66];
    // The drive: a light band from the bottom middle to the horizon.
    const half = 0.06 + 0.22 * Math.max(0, (v - horizon) / (1 - horizon));
    if (v >= horizon && Math.abs(u - 0.5 - 0.1 * (1 - v)) < half) rgb = [128, 126, 120];
    for (const tree of trees) {
      if (Math.hypot((u - tree.x) * 16 / 9, v - tree.y) < tree.r) rgb = [42, 66, 46];
    }
    return rgb;
  });
}

/**
 * The bands still: dark grey, with a magenta band across at a quarter of the way down and a red one at three
 * quarters, and a cyan band down at a quarter of the way across and a yellow one at three quarters. Where the page
 * shows them says where the picture is on screen, whatever its size and proportions.
 */
// The lower band uses red so the scan does not pick up the orange zone outline.
const BANDS = { magenta: [255, 0, 255], red: [255, 0, 0], cyan: [0, 255, 255], yellow: [255, 255, 0] } as const;
function bandsStill(width: number, height: number) {
  const half = 0.012;
  return png(width, height, (u, v) => {
    if (Math.abs(v - 0.25) < half) return [...BANDS.magenta];
    if (Math.abs(v - 0.75) < half) return [...BANDS.red];
    if (Math.abs(u - 0.25) < half) return [...BANDS.cyan];
    if (Math.abs(u - 0.75) < half) return [...BANDS.yellow];
    return [40, 40, 40];
  });
}

/**
 * Where the bands of `bandsStill` are on screen inside `box` (an element's box): the middle of each band, in page
 * pixels. With `shots`, they are found in a screenshot of the box decoded by the page itself, and must be where the
 * whole picture puts them; without, that place is used and no screenshot is taken.
 */
async function bandsOnScreen(page: Page, box: { x: number; y: number; width: number; height: number }, shots: Policy | null) {
  const expected = {
    magenta: box.y + box.height * 0.25, red: box.y + box.height * 0.75,
    cyan: box.x + box.width * 0.25, yellow: box.x + box.width * 0.75,
  };
  if (!shots) return expected;
  // In WebKit, Playwright's screenshot adds a <style> of its own, which the page's content policy refuses: that
  // refusal is the test tool's, not the page's, so it is taken off the page's list (and only it: one per screenshot,
  // while the screenshot is taken). The same steps run without screenshots too, with no filter at all.
  const shot = await shots.shoot(async () => {
    const before = await page.evaluate(() => (window as TestWindow).__cspViolations?.length ?? 0);
    const taken = await page.screenshot({ clip: box, caret: 'initial' });
    await page.evaluate((before) => {
      const violations = (window as TestWindow).__cspViolations;
      if (violations && violations.length === before + 1 && violations[before] === 'style-src-elem: inline') violations.splice(before, 1);
    }, before);
    return taken;
  });
  const found = await page.evaluate(async ({ data, bands }) => {
    const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const context = canvas.getContext('2d')!;
    context.drawImage(bitmap, 0, 0);
    const { data: pixels, width, height } = context.getImageData(0, 0, bitmap.width, bitmap.height);
    const near = (at: number, rgb: readonly number[]) => Math.abs(pixels[at] - rgb[0]) < 40 && Math.abs(pixels[at + 1] - rgb[1]) < 40 && Math.abs(pixels[at + 2] - rgb[2]) < 40;
    const middle = (hits: number[]) => (hits.length ? (hits[0] + hits[hits.length - 1] + 1) / 2 : NaN);
    // Rows are looked for down the middle column, columns along the row half way between the two rows (neither crosses there).
    const rows = (rgb: readonly number[]) => middle(Array.from({ length: height }, (_, y) => y).filter((y) => near((y * width + Math.floor(width / 2)) * 4, rgb)));
    const columns = (rgb: readonly number[]) => middle(Array.from({ length: width }, (_, x) => x).filter((x) => near((Math.floor(height / 2) * width + x) * 4, rgb)));
    return { scale: bitmap.width, magenta: rows(bands.magenta), red: rows(bands.red), cyan: columns(bands.cyan), yellow: columns(bands.yellow) };
  }, { data: shot.toString('base64'), bands: BANDS });
  const scale = found.scale / box.width;
  const seen = {
    magenta: box.y + found.magenta / scale, red: box.y + found.red / scale,
    cyan: box.x + found.cyan / scale, yellow: box.x + found.yellow / scale,
  };
  // Within the screenshot's whole pixels (and the band's softened edges).
  for (const band of ['magenta', 'red', 'cyan', 'yellow'] as const) expect(Math.abs(seen[band] - expected[band]), band).toBeLessThan(3);
  return seen;
}

const editor = (page: Page) => page.locator('[data-settings-dialog="area-editor"]');
const canvas = (page: Page) => page.locator('[data-outline-canvas]');
const save = (page: Page) => page.locator('[data-area-save]');
const hint = (page: Page) => page.locator('[data-area-hint]');

/** A closed outline is drawn whole, with a body to move it by: an open one has none. */
const outlineBody = (page: Page) => page.locator('[data-outline-body]');
/** The drawn edges marked as crossing, by their first point's index. */
const marked = (page: Page) => page.locator('[data-edge].crossing').evaluateAll((edges) => edges.map((edge) => Number(edge.getAttribute('data-edge'))));

/** The points the editor shows now, as numbers (the test build's own attribute: the shipped build has none). */
async function shown(page: Page): Promise<Point[]> {
  const text = (await canvas(page).getAttribute('data-points')) ?? '';
  return text ? text.split(' ').map((pair) => { const [x, y] = pair.split(',').map(Number); return { x, y }; }) : [];
}

/** Where a fraction of the picture is on the page: of the editor's picture, whatever the drawing around it. */
async function spot(page: Page, p: Point) {
  const box = (await editor(page).locator('[data-camera-still]').boundingBox())!;
  return { x: box.x + p.x * box.width, y: box.y + p.y * box.height };
}

async function clickAt(page: Page, p: Point) {
  const at = await spot(page, p);
  await page.mouse.click(at.x, at.y);
}

async function mouseDrag(page: Page, from: Point, to: Point) {
  const a = await spot(page, from);
  const b = await spot(page, to);
  await page.mouse.move(a.x, a.y);
  await page.mouse.down();
  await page.mouse.move(b.x, b.y, { steps: 8 });
  await page.mouse.up();
}

/**
 * A drag as Pointer Events of `type` (pressed `offset` pixels from `from`, let go on `to`), sent to the picture by the page itself: for a pointer the browser can't be
 * driven with from here (a finger in WebKit, a pen in WebKit). The page's handlers get the same events as from a
 * device, with `pointerType` set.
 */
async function syntheticDrag(page: Page, type: 'touch' | 'pen', from: Point, to: Point, offset = { x: 0, y: 0 }) {
  const a = await spot(page, from);
  const b = await spot(page, to);
  await page.evaluate(({ type, a, b, offset }) => {
    const target = document.querySelector('[data-outline-canvas] svg')!;
    const send = (name: string, x: number, y: number, buttons: number) => target.dispatchEvent(new PointerEvent(name, {
      pointerId: 7, pointerType: type, isPrimary: true, clientX: x, clientY: y, button: 0, buttons, bubbles: true, cancelable: true, composed: true,
    }));
    const x0 = a.x + offset.x;
    const y0 = a.y + offset.y;
    send('pointerdown', x0, y0, 1);
    for (let i = 1; i <= 8; i++) send('pointermove', x0 + ((b.x - x0) * i) / 8, y0 + ((b.y - y0) * i) / 8, 1);
    send('pointerup', b.x, b.y, 0);
  }, { type, a, b, offset });
}

/** A finger's drag through Chrome's own touch input (DevTools protocol): real touch events, pointerType touch. */
async function touchDrag(page: Page, from: Point, to: Point, offset = { x: 0, y: 0 }) {
  const a = await spot(page, from);
  const b = await spot(page, to);
  const session = await page.context().newCDPSession(page);
  const x0 = a.x + offset.x;
  const y0 = a.y + offset.y;
  await session.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: x0, y: y0 }] });
  for (let i = 1; i <= 8; i++) {
    await session.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: x0 + ((b.x - x0) * i) / 8, y: y0 + ((b.y - y0) * i) / 8 }] });
  }
  await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await session.detach();
}

/** A pen's drag through Chrome's own input (DevTools protocol): mouse events with pointerType pen. */
async function penDrag(page: Page, from: Point, to: Point) {
  const a = await spot(page, from);
  const b = await spot(page, to);
  const session = await page.context().newCDPSession(page);
  await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: a.x, y: a.y, pointerType: 'pen' });
  await session.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: a.x, y: a.y, button: 'left', buttons: 1, clickCount: 1, pointerType: 'pen' });
  for (let i = 1; i <= 8; i++) {
    await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: a.x + ((b.x - a.x) * i) / 8, y: a.y + ((b.y - a.y) * i) / 8, button: 'left', buttons: 1, pointerType: 'pen' });
  }
  await session.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: b.x, y: b.y, button: 'left', buttons: 0, clickCount: 1, pointerType: 'pen' });
  await session.detach();
}

/** Points equal to the picture's pixel grid: what a click lands on can be off by up to a pixel. */
function near(actual: readonly Point[], expected: readonly Point[], within = 0.01) {
  expect(actual.length, JSON.stringify(actual)).toBe(expected.length);
  actual.forEach((p, i) => {
    expect(Math.abs(p.x - expected[i].x), `point ${i} x: ${JSON.stringify(actual)}`).toBeLessThanOrEqual(within);
    expect(Math.abs(p.y - expected[i].y), `point ${i} y: ${JSON.stringify(actual)}`).toBeLessThanOrEqual(within);
  });
}

const zonePut = (page: Page) => page.waitForRequest((request: Request) => request.method() === 'PUT' && new URL(request.url()).pathname.startsWith('/v0/zones/'));
const maskPut = (page: Page) => page.waitForRequest((request: Request) => request.method() === 'PUT' && new URL(request.url()).pathname.startsWith('/v0/masks/'));

test.describe('settings zones and masks editor', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  /** Camera 1 (drawn on) and Camera 2 (Disabled for its test). */
  let A: string, B: string;
  const still = yardStill();

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    [A, B] = fixture.cameras.map((camera) => camera.id);
    await fixture.picturesReadable();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, picture = still) {
    await useLoopbackApp(context, fixture.origin);
    // Every camera picture is a generated still: no camera's picture is ever shown.
    await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(picture)));
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  /** Deletes every zone and mask on the server, so each test starts from none. */
  async function clear() {
    for (const [list, path] of [['/zones', '/zones/'], ['/masks', '/masks/']] as const) {
      const page = await fixture.api<{ items: { id: string; version: number }[] }>('GET', list);
      for (const item of page.value.items) await fixture.api('DELETE', path + item.id, undefined, { 'If-Match': `"${item.version}"` });
    }
  }

  async function putZone(camera: string, name: string, polygon: Point[], classes: number[] = []) {
    const id = randomUUID();
    await fixture.api('PUT', '/zones/' + id, { camera_id: camera, name, polygon, classes } satisfies PutZone, { 'If-None-Match': '*' });
    return id;
  }

  const square = (x: number, y: number, size = 0.2): Point[] => [{ x, y }, { x: x + size, y }, { x: x + size, y: y + size }, { x, y: y + size }];

  async function cameraPage(page: Page, camera: string) {
    await page.goto(`${fixture.origin}/settings/cameras/${camera}`);
    await expect(page.locator('[data-settings-group="zones"]')).toBeVisible();
  }

  test('a zone drawn with the mouse is saved, read back and drawn the same (a round trip)', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const other = await putZone(A, 'Lawn', square(0.05, 0.6, 0.15));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await expect(editor(page)).toBeVisible();
    await expect(page.locator('[data-area-editor="zone"]')).toBeVisible();
    // The picture is the still, with the other zone faint for reference.
    await expect(editor(page).locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
    await expect(editor(page).locator('[data-other-outline]')).toHaveCount(1);
    await expect(hint(page)).toHaveText('Click or tap on the picture to add the first point.');
    await expect(save(page)).toBeDisabled();

    await page.locator('[data-area-name]').fill('Driveway');
    const drawn = [{ x: 0.3, y: 0.5 }, { x: 0.7, y: 0.5 }, { x: 0.8, y: 0.9 }, { x: 0.2, y: 0.9 }];
    for (const p of drawn) await clickAt(page, p);
    near(await shown(page), drawn);
    await expect(outlineBody(page)).toHaveCount(0);
    // Not closed yet: Save waits.
    await expect(save(page)).toBeDisabled();
    // Pressing the first point closes the outline.
    await clickAt(page, drawn[0]);
    await expect(outlineBody(page)).toHaveCount(1);
    // A class chosen; none would mean any.
    const person = page.locator('[data-area-class="1"]');
    await person.click();
    await expect(person).toHaveAttribute('aria-pressed', 'true');
    await expect(save(page)).toBeEnabled();

    const sent = zonePut(page);
    await save(page).click();
    const put = await sent;
    expect(put.headers()['if-none-match']).toBe('*');
    expect(put.headers()['if-match']).toBeUndefined();
    const body = put.postDataJSON() as PutZone;
    expect(body.camera_id).toBe(A);
    expect(body.name).toBe('Driveway');
    expect(body.classes).toEqual([1]);
    near(body.polygon, drawn);
    await expect(editor(page)).toHaveCount(0);
    const id = new URL(put.url()).pathname.split('/').at(-1)!;
    await expect(page.locator(`[data-zone="${id}"]`)).toContainText('Driveway');
    await expect(page.locator(`[data-zone-shape="${id}"]`)).toHaveCount(1);

    // Read back: the server has the outline as sent, and the editor draws exactly what it has.
    const stored = (await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value;
    expect(stored.version).toBe(1);
    expect(stored.value.polygon).toEqual(body.polygon);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(editor(page)).toBeVisible();
    await expect(page.locator('[data-area-name]')).toHaveValue('Driveway');
    expect(await shown(page)).toEqual(stored.value.polygon);
    await expect(outlineBody(page)).toHaveCount(1);
    await expect(page.locator('[data-area-class="1"]')).toHaveAttribute('aria-pressed', 'true');
    // Closing with nothing changed sends nothing.
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    expect(other).toBeTruthy();
    await policy('the round trip');
  });
  test('drags with a mouse, a finger and a pen move points, add points on edges and move the whole outline, inside the picture', async ({ context, page, browserName }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.4));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(outlineBody(page)).toHaveCount(1);
    near(await shown(page), square(0.2, 0.2, 0.4), 0);

    // Mouse: a point dragged.
    await mouseDrag(page, { x: 0.6, y: 0.2 }, { x: 0.7, y: 0.15 });
    near(await shown(page), [{ x: 0.2, y: 0.2 }, { x: 0.7, y: 0.15 }, { x: 0.6, y: 0.6 }, { x: 0.2, y: 0.6 }]);
    // Mouse: the + in the middle of the last edge dragged out adds a point there.
    await mouseDrag(page, { x: 0.2, y: 0.4 }, { x: 0.1, y: 0.4 });
    near(await shown(page), [{ x: 0.2, y: 0.2 }, { x: 0.7, y: 0.15 }, { x: 0.6, y: 0.6 }, { x: 0.2, y: 0.6 }, { x: 0.1, y: 0.4 }]);
    // Mouse: the inside dragged moves all of it.
    await mouseDrag(page, { x: 0.4, y: 0.4 }, { x: 0.45, y: 0.45 });
    let expected = [{ x: 0.25, y: 0.25 }, { x: 0.75, y: 0.2 }, { x: 0.65, y: 0.65 }, { x: 0.25, y: 0.65 }, { x: 0.15, y: 0.45 }];
    near(await shown(page), expected);

    // A finger: pressed 15 px beside a point still takes it (a finger's reach is wider than a mouse's).
    const off = { x: 15, y: 0 };
    if (browserName === 'chromium') await touchDrag(page, expected[2], { x: 0.7, y: 0.75 }, off);
    else await syntheticDrag(page, 'touch', expected[2], { x: 0.7, y: 0.75 }, off);
    expected = [expected[0], expected[1], { x: 0.7, y: 0.75 }, expected[3], expected[4]];
    near(await shown(page), expected, 0.02);
    // The same 15 px beside a point with the mouse, outside the outline, takes nothing.
    const before = await shown(page);
    const a = await spot(page, expected[1]);
    await page.mouse.move(a.x + 15, a.y - 15);
    await page.mouse.down();
    await page.mouse.move(a.x + 60, a.y - 30, { steps: 4 });
    await page.mouse.up();
    expect(await shown(page)).toEqual(before);

    // A pen: a point dragged.
    if (browserName === 'chromium') await penDrag(page, expected[4], { x: 0.1, y: 0.5 });
    else await syntheticDrag(page, 'pen', expected[4], { x: 0.1, y: 0.5 });
    expected = [...expected.slice(0, 4), { x: 0.1, y: 0.5 }];
    near(await shown(page), expected, 0.02);

    // A point dragged past the picture's edge stays on it.
    const corner = await spot(page, expected[0]);
    const box = (await canvas(page).boundingBox())!;
    await page.mouse.move(corner.x, corner.y);
    await page.mouse.down();
    await page.mouse.move(box.x - 40, box.y - 40, { steps: 6 });
    await page.mouse.up();
    expect((await shown(page))[0]).toEqual({ x: 0, y: 0 });

    // Saved against the version the editor opened, with what it shows.
    const drawn = await shown(page);
    const sent = zonePut(page);
    await save(page).click();
    const put = await sent;
    expect(put.headers()['if-match']).toBe('"1"');
    expect((put.postDataJSON() as PutZone).polygon).toEqual(drawn);
    await expect(editor(page)).toHaveCount(0);
    await expect.poll(async () => (await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value.value.polygon).toEqual(drawn);
    await policy('drags');
  });

  test('drawing with the keyboard alone: add points, close, move a point, remove one, add one on an edge, move it all, save', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    const focused = (selector: string) => page.evaluate((selector) => !!document.activeElement?.matches(selector), selector);
    async function tabTo(selector: string, key: 'Tab' | 'Shift+Tab' = 'Tab') {
      for (let i = 0; i < 40 && !(await focused(selector)); i++) await page.keyboard.press(key);
      expect(await focused(selector), selector).toBe(true);
    }
    await page.locator('[data-add-zone]').focus();
    await page.keyboard.press('Enter');
    await expect(editor(page)).toBeVisible();
    expect(await focused('[data-area-name]')).toBe(true);
    await page.keyboard.type('Steps');
    await page.keyboard.press('Tab');
    expect(await focused('[data-outline-canvas]')).toBe(true);
    await expect(page.locator('[data-cross]')).toHaveCount(1);
    // The cross starts in the middle; Shift+arrow moves it 5% of the picture, Enter adds a point there.
    const press = async (key: string, times: number) => { for (let i = 0; i < times; i++) await page.keyboard.press(key); };
    await press('Shift+ArrowLeft', 4);
    await press('Shift+ArrowUp', 4);
    await page.keyboard.press('Enter');
    await press('Shift+ArrowRight', 8);
    await page.keyboard.press('Enter');
    await press('Shift+ArrowDown', 8);
    await page.keyboard.press('Enter');
    await press('Shift+ArrowLeft', 8);
    await page.keyboard.press('Enter');
    near(await shown(page), square(0.3, 0.3, 0.4), 0.00001);
    await expect(save(page)).toBeDisabled();

    // Enter on the first point closes the outline.
    await tabTo('[data-point="0"]');
    await page.keyboard.press('Enter');
    await expect(outlineBody(page)).toHaveCount(1);
    // A point moves with the arrow keys (1% a press).
    await tabTo('[data-point="1"]');
    await press('ArrowRight', 5);
    near([(await shown(page))[1]], [{ x: 0.75, y: 0.3 }], 0.00001);
    // Delete removes the focused point.
    await tabTo('[data-point="2"]');
    await page.keyboard.press('Delete');
    near(await shown(page), [{ x: 0.3, y: 0.3 }, { x: 0.75, y: 0.3 }, { x: 0.3, y: 0.7 }], 0.00001);
    // Enter on the + of the closing edge (the third point to the first) adds a point there, which takes the focus.
    await tabTo('[data-middle="2"]', 'Shift+Tab');
    await page.keyboard.press('Enter');
    near(await shown(page), [{ x: 0.3, y: 0.3 }, { x: 0.75, y: 0.3 }, { x: 0.3, y: 0.7 }, { x: 0.3, y: 0.5 }], 0.00001);
    expect(await focused('[data-point="3"]')).toBe(true);
    await press('ArrowLeft', 10);
    // The outline moves with the arrow keys when it has the focus.
    await tabTo('[data-outline-body]', 'Shift+Tab');
    await press('ArrowDown', 2);
    const drawn = [{ x: 0.3, y: 0.32 }, { x: 0.75, y: 0.32 }, { x: 0.3, y: 0.72 }, { x: 0.2, y: 0.52 }];
    near(await shown(page), drawn, 0.00001);
    // Remove Point, a control, removes the point last chosen; Start Over is there too.
    await tabTo('[data-point="3"]');
    await tabTo('[data-area-remove-point]');
    await page.keyboard.press('Enter');
    near(await shown(page), drawn.slice(0, 3), 0.00001);

    await tabTo('[data-area-save]');
    const sent = zonePut(page);
    await page.keyboard.press('Enter');
    const body = (await sent).postDataJSON() as PutZone;
    expect(body.name).toBe('Steps');
    near(body.polygon, drawn.slice(0, 3), 0.00001);
    await expect(editor(page)).toHaveCount(0);
    await policy('the keyboard');
  });

  test('crossing edges, too few points and a too small outline are refused while drawing', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await page.locator('[data-area-name]').fill('Bow');
    // Close Outline needs three points.
    await clickAt(page, { x: 0.2, y: 0.2 });
    await clickAt(page, { x: 0.6, y: 0.6 });
    await expect(page.locator('[data-area-close]')).toBeDisabled();
    await clickAt(page, { x: 0.6, y: 0.2 });
    await clickAt(page, { x: 0.2, y: 0.6 });
    await page.locator('[data-area-close]').click();
    // A bow tie: its edges cross, they're marked, and Save is unavailable.
    await expect.poll(() => marked(page)).toEqual([0, 2]);
    await expect(hint(page)).toHaveText('Its edges cross where they’re marked. Move a point so the outline doesn’t cross itself.');
    await expect(page.locator('[data-area-hint]')).toHaveAttribute('data-area-problem', 'yes');
    await expect(save(page)).toBeDisabled();
    // Moving one point above the top edge untangles it.
    await mouseDrag(page, { x: 0.6, y: 0.6 }, { x: 0.4, y: 0.05 });
    await expect.poll(() => marked(page)).toEqual([]);
    await expect(page.locator('[data-area-hint]')).toHaveAttribute('data-area-problem', 'no');
    await expect(save(page)).toBeEnabled();
    // Fewer than three points left after removing: said, and refused.
    await page.locator('[data-area-remove-point]').click();
    await page.locator('[data-area-remove-point]').click();
    await expect(hint(page)).toHaveText('An outline needs at least 3 points. Add more on the picture.');
    await expect(save(page)).toBeDisabled();
    // Too small: a point dragged onto the line through the other two leaves no area.
    await page.locator('[data-area-start-over]').click();
    for (const p of [{ x: 0.3, y: 0.5 }, { x: 0.5, y: 0.5 }, { x: 0.4, y: 0.6 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await expect(save(page)).toBeEnabled();
    await mouseDrag(page, { x: 0.4, y: 0.6 }, { x: 0.4, y: 0.5 });
    await expect(hint(page)).toHaveText('It’s too small to use. Make it larger.');
    await expect(save(page)).toBeDisabled();
    await policy('refused while drawing');
  });

  test('at 32 zones Add Zone is unavailable and says why; a name taken on the camera is refused', async ({ context, page }) => {
    test.setTimeout(180_000);
    await clear();
    const ids: string[] = [];
    for (let i = 0; i < 32; i++) ids.push(await putZone(A, `Zone ${i + 1}`, square((i % 8) * 0.12, Math.floor(i / 8) * 0.24, 0.1)));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await expect(page.locator('[data-zone]')).toHaveCount(32);
    await expect(page.locator('[data-add-zone]')).toBeDisabled();
    await expect(page.locator('[data-add-mask]')).toBeEnabled();
    await expect(page.locator('[data-zones-limit]')).toHaveText('This camera has 32 zones, the most it can have. Delete one to add another.');

    // One deleted elsewhere: Add Zone is back.
    await fixture.api('DELETE', '/zones/' + ids[31], undefined, { 'If-Match': '"1"' });
    await expect(page.locator('[data-add-zone]')).toBeEnabled();
    await expect(page.locator('[data-zones-limit]')).toHaveCount(0);
    await page.locator('[data-add-zone]').click();
    // A name another zone on this camera has (after trimming) is refused as it is typed.
    await page.locator('[data-area-name]').fill('  Zone 2 ');
    await expect(page.locator('[data-area-name-problem]')).toHaveText('Another zone on this camera is called “Zone 2”. Choose another name.');
    for (const p of [{ x: 0.2, y: 0.8 }, { x: 0.6, y: 0.8 }, { x: 0.6, y: 0.95 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await expect(save(page)).toBeDisabled();
    await page.locator('[data-area-name]').fill('Zone 33');
    await expect(page.locator('[data-area-name-problem]')).toHaveCount(0);
    await expect(save(page)).toBeEnabled();
    // Another device adds the 32nd meanwhile: the editor says so and Save is unavailable.
    await putZone(A, 'Zone 32 again', square(0.9, 0.9, 0.05));
    await expect(hint(page)).toHaveText('This camera has 32 zones, the most it can have. Delete one to add another.');
    await expect(save(page)).toBeDisabled();
    await page.locator('[data-area-cancel]').click();
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    await policy('the 32 limit');
    await clear();
  });

  test('a 412 is reviewed with both outlines and never overwrites; a change seen in the mirror first offers the review too', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.3));
    await open(context, page);
    const mirror = await holdableMirror(page);
    // The browser logs the 412 it was answered.
    const policy = await watch(page, [/status of 412/]);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(outlineBody(page)).toHaveCount(1);

    // Another device moves the outline while the page hears nothing of it.
    mirror.hold();
    const theirs = square(0.5, 0.4, 0.3);
    await fixture.api('PUT', '/zones/' + id, { camera_id: A, name: 'Porch', classes: [], polygon: theirs } satisfies PutZone, { 'If-Match': '"1"' });
    await mouseDrag(page, { x: 0.5, y: 0.5 }, { x: 0.55, y: 0.6 });
    const mine = await shown(page);
    const puts: Request[] = [];
    page.on('request', (request) => { if (request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/zones/${id}`) puts.push(request); });
    await save(page).click();
    // The 412 is reviewed: both outlines drawn, a choice for the outline, nothing written over theirs.
    await expect(page.locator('[data-area-review]')).toBeVisible();
    await expect(page.locator('[data-review-field="polygon"]')).toContainText('Theirs: the dashed outline');
    await expect(page.locator('[data-theirs-outline]')).toHaveCount(1);
    expect(await shown(page)).toEqual(mine);
    await expect(save(page)).toBeDisabled();
    expect(puts.map((request) => request.headers()['if-match'])).toEqual(['"1"']);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value.value.polygon).toEqual(theirs);
    // Keeping mine: sent against their version.
    await page.locator('[data-review-field="polygon"] input[value="yours"]').check();
    await page.locator('[data-review-take]').click();
    await expect(page.locator('[data-theirs-outline]')).toHaveCount(0);
    const sent = zonePut(page);
    await save(page).click();
    expect((await sent).headers()['if-match']).toBe('"2"');
    await expect(editor(page)).toHaveCount(0);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value.value.polygon).toEqual(mine);
    mirror.release();

    // The mirror first: renamed elsewhere while the editor is open, the editor says so and offers Review Changes.
    await expect.poll(async () => page.locator(`[data-zone="${id}"]`).count()).toBe(1);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(page.locator('[data-area-name]')).toHaveValue('Porch');
    await page.locator('[data-area-name]').fill('Front porch');
    await fixture.api('PUT', '/zones/' + id, { camera_id: A, name: 'Steps', classes: [], polygon: mine } satisfies PutZone, { 'If-Match': '"3"' });
    await expect(page.locator('[data-row-line]')).toContainText('Changed on another device while you were editing.');
    await page.locator('[data-row-line-action="review"]').click();
    await expect(page.locator('[data-review-field="name"]')).toContainText('Theirs: “Steps”');
    await expect(page.locator('[data-review-field="name"]')).toContainText('Yours: “Front porch”');
    await page.locator('[data-review-field="name"] input[value="theirs"]').check();
    await page.locator('[data-review-take]').click();
    await expect(page.locator('[data-area-name]')).toHaveValue('Steps');
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value.version).toBe(4);
    await policy('the review');
  });

  test('a name with an invisible character is refused beside the field; the server’s refusal (422) is shown and the editor stays open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const mirror = await holdableMirror(page);
    const policy = await watch(page, [/status of 422/]);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    for (const p of [{ x: 0.2, y: 0.2 }, { x: 0.6, y: 0.2 }, { x: 0.6, y: 0.6 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    // A name with a zero-width space: the server would refuse it, so the editor does, with its reason beside the field.
    await page.locator('[data-area-name]').fill('Drive\u200Bway');
    await expect(page.locator('[data-area-name-problem]')).toHaveText('Names can’t contain invisible or control characters.');
    await expect(save(page)).toBeDisabled();

    // A name another device took while this page heard nothing of it: the editor can't know, the server refuses it.
    mirror.hold();
    await putZone(A, 'Gate', square(0.7, 0.7, 0.1));
    await page.locator('[data-area-name]').fill('Gate');
    await expect(page.locator('[data-area-name-problem]')).toHaveCount(0);
    const sent = page.waitForResponse((response) => response.request().method() === 'PUT' && new URL(response.url()).pathname.startsWith('/v0/zones/'));
    await save(page).click();
    const answer = await sent;
    expect(answer.status()).toBe(422);
    // The server says which check refused it (refusal_reasons.v1), and the line says that in words.
    expect(await answer.json()).toMatchObject({ code: 'invalid_value', reason: 'name_taken', field: 'name' });
    await expect(page.locator('[data-row-line="bad"]')).toHaveText('The server didn’t accept this zone. Another one on this camera already has this name.');
    await expect(editor(page)).toBeVisible();
    // Fixed and saved: the same zone, with the same outline.
    await page.locator('[data-area-name]').fill('Gate 2');
    const again = zonePut(page);
    await save(page).click();
    expect(((await again).postDataJSON() as PutZone).name).toBe('Gate 2');
    await expect(editor(page)).toHaveCount(0);
    mirror.release();
    await policy('a refusal');
  });

  test('a Disabled camera: the editor opens on the empty frame, and drawing and saving a mask still work', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await fixture.setCameraState(B, 'disabled');
    try {
      await open(context, page);
      const policy = await watch(page);
      await cameraPage(page, B);
      await expect(page.locator(`[data-camera-page="${B}"]`)).toHaveAttribute('data-state', 'disabled');
      await page.locator('[data-add-mask]').click();
      await expect(page.locator('[data-area-editor="mask"]')).toBeVisible();
      await expect(editor(page).locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'empty');
      await expect(editor(page).locator('[data-still-empty]')).toHaveText('No picture while the camera is disabled.');
      await page.locator('[data-area-name]').fill('Hedge');
      const drawn = [{ x: 0.1, y: 0.1 }, { x: 0.4, y: 0.1 }, { x: 0.4, y: 0.3 }];
      for (const p of drawn) await clickAt(page, p);
      await clickAt(page, drawn[0]);
      await page.locator('[data-area-applies] input[value="motion_and_detection"]').check();
      const sent = maskPut(page);
      await save(page).click();
      const body = (await sent).postDataJSON() as PutMask;
      expect(body).toMatchObject({ camera_id: B, name: 'Hedge', applies_to: 'motion_and_detection' });
      near(body.polygon, drawn);
      await expect(editor(page)).toHaveCount(0);
      const id = new URL((await sent).url()).pathname.split('/').at(-1)!;
      await expect(page.locator(`[data-mask="${id}"]`)).toContainText('mask · motion and detection');
      expect((await fixture.api<Item_for_Mask>('GET', '/masks/' + id)).value.value.applies_to).toBe('motion_and_detection');
      await policy('a disabled camera');
    } finally {
      await fixture.setCameraState(B, 'active');
    }
  });

  test('Esc and Cancel never save: they close at once when nothing changed, ask first when something did, and Esc puts a drag back', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.3));
    await open(context, page);
    const policy = await watch(page);
    const writes: string[] = [];
    page.on('request', (request) => { if (request.method() !== 'GET') writes.push(`${request.method()} ${new URL(request.url()).pathname}`); });
    await cameraPage(page, A);

    // Nothing changed: Esc closes.
    await page.locator('[data-add-zone]').click();
    await expect(editor(page)).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(editor(page)).toHaveCount(0);
    // A point added: Esc asks first, and Esc again closes without saving.
    await page.locator('[data-add-zone]').click();
    await clickAt(page, { x: 0.5, y: 0.5 });
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-area-discard]')).toHaveText('Discard your changes? Cancel again to close without saving.');
    await expect(editor(page)).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(editor(page)).toHaveCount(0);

    // Esc during a drag puts the point back and leaves the editor open, with nothing to discard.
    await page.locator(`[data-edit-zone="${id}"]`).click();
    const start = await shown(page);
    const a = await spot(page, start[2]);
    await page.mouse.move(a.x, a.y);
    await page.mouse.down();
    await page.mouse.move(a.x + 80, a.y + 40, { steps: 5 });
    expect(await shown(page)).not.toEqual(start);
    await page.keyboard.press('Escape');
    expect(await shown(page)).toEqual(start);
    await page.mouse.up();
    expect(await shown(page)).toEqual(start);
    await expect(editor(page)).toBeVisible();
    await expect(page.locator('[data-area-discard]')).toHaveCount(0);
    // Cancel with nothing changed closes at once.
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    // Cancel after a change asks first; Cancel again closes.
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await page.locator('[data-area-name]').fill('Porch steps');
    await page.locator('[data-area-cancel]').click();
    await expect(page.locator('[data-area-discard]')).toBeVisible();
    await expect(editor(page)).toBeVisible();
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);

    expect(writes).toEqual([]);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value).toMatchObject({ version: 1, value: { name: 'Porch' } });
    await policy('Esc and Cancel');
  });

  for (const shots of [true, false]) test(`the whole picture, never cropped: a 4:3 still, and a 4:3 camera with a 16:9 still; a click on a band saves where the band is in the frame, before and after a resize (${shots ? 'bands found in screenshots' : 'no screenshots, no filter: no content-policy report at all'})`, async ({ context, page, browserName }) => {
    test.setTimeout(180_000);
    await clear();
    await open(context, page, { width: 1440, height: 900 }, bandsStill(640, 480));
    // WebKit logs the refusal of the screenshot's own <style> (bandsOnScreen), allowed only while a screenshot is
    // taken. Without screenshots nothing is allowed or taken off: every report fails the test.
    const policy = await watch(page, [], shots && browserName === 'webkit' ? [/^Refused to apply a stylesheet because/] : []);
    const shooter = shots ? policy : null;
    await cameraPage(page, A);
    // The group's still has the picture's proportions too, and its outlines sit on the same box.
    const group = page.locator('[data-zones-picture] [data-camera-still]');
    await expect(group).toHaveAttribute('data-camera-still', 'picture');
    await expect.poll(async () => { const box = (await group.boundingBox())!; return Math.abs(box.height / box.width - 0.75); }).toBeLessThan(0.01);

    async function drawOnBands(name: string, resize: { width: number; height: number }, ratio: number) {
      await page.locator('[data-add-zone]').click();
      const still = editor(page).locator('[data-camera-still]');
      await expect(still).toHaveAttribute('data-camera-still', 'picture');
      await expect.poll(async () => { const box = (await still.boundingBox())!; return Math.abs(box.height / box.width - ratio); }).toBeLessThan(0.01);
      await page.locator('[data-area-name]').fill(name);
      // Where the cyan band crosses the magenta one: a quarter across, a quarter down.
      let bands = await bandsOnScreen(page, (await still.boundingBox())!, shooter);
      await page.mouse.click(bands.cyan, bands.magenta);
      // A new size for the page: the picture is drawn again at another size, and the bands are found again.
      await page.setViewportSize(resize);
      await expect.poll(async () => { const box = (await still.boundingBox())!; return Math.abs(box.height / box.width - ratio); }).toBeLessThan(0.01);
      bands = await bandsOnScreen(page, (await still.boundingBox())!, shooter);
      await page.mouse.click(bands.yellow, bands.magenta);
      await page.mouse.click(bands.yellow, bands.red);
      await page.locator('[data-area-close]').click();
      const sent = zonePut(page);
      await save(page).click();
      const body = (await sent).postDataJSON() as PutZone;
      near(body.polygon, [{ x: 0.25, y: 0.25 }, { x: 0.75, y: 0.25 }, { x: 0.75, y: 0.75 }]);
      await expect(editor(page)).toHaveCount(0);
      return new URL((await sent).url()).pathname.split('/').at(-1)!;
    }

    // A 4:3 picture, with no proportions set for the camera: its own.
    const first = await drawOnBands('Quarter', { width: 1100, height: 760 }, 0.75);
    // The group draws the saved zone over the same place in the frame: its box (with its stroke) centred between the bands.
    const box = (await group.boundingBox())!;
    const bands = await bandsOnScreen(page, box, shooter);
    const shape = (await page.locator(`[data-zone-shape="${first}"]`).boundingBox())!;
    expect(Math.abs(shape.x + shape.width / 2 - (bands.cyan + bands.yellow) / 2)).toBeLessThan(2);
    expect(Math.abs(shape.y + shape.height / 2 - (bands.magenta + bands.red) / 2)).toBeLessThan(2);
    expect(Math.abs(shape.width - (bands.yellow - bands.cyan))).toBeLessThan(10);
    expect(Math.abs(shape.height - (bands.red - bands.magenta))).toBeLessThan(10);

    // A camera whose picture proportions are 4:3 with a 16:9 still: drawn 4:3, the whole frame stretched to it.
    await clear();
    const current = await fixture.api<Item_for_CameraAnalysis>('GET', `/cameras/${A}/analysis`);
    await fixture.api('PUT', `/cameras/${A}/analysis`, { ...current.value.value, display_aspect: '4:3' }, { 'If-Match': current.etag ?? '' });
    try {
      await context.unroute(CAMERA_PICTURE);
      await context.route(CAMERA_PICTURE, (route) => route.fulfill(standInPicture(bandsStill(640, 360))));
      await page.setViewportSize({ width: 1440, height: 900 });
      await cameraPage(page, A);
      await drawOnBands('Stretched', { width: 1000, height: 800 }, 0.75);
    } finally {
      const now = await fixture.api<Item_for_CameraAnalysis>('GET', `/cameras/${A}/analysis`);
      const { display_aspect: _, ...rest } = now.value.value as Record<string, unknown>;
      await fixture.api('PUT', `/cameras/${A}/analysis`, rest, { 'If-Match': now.etag ?? '' });
    }
    await policy('the whole picture');
  });

  test('handles at the picture’s edge are drawn whole and can be grabbed from outside the picture', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Edge', [{ x: 0, y: 0 }, { x: 0.4, y: 0 }, { x: 0.4, y: 0.4 }, { x: 0, y: 0.4 }]);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(outlineBody(page)).toHaveCount(1);
    const still = (await editor(page).locator('[data-camera-still]').boundingBox())!;
    const handle = (await page.locator('[data-point="0"]').boundingBox())!;
    // The corner point is at the picture's corner, and its whole handle is drawn: the part outside the picture is the handle too.
    expect(Math.abs(handle.x + handle.width / 2 - still.x)).toBeLessThan(1.5);
    expect(Math.abs(handle.y + handle.height / 2 - still.y)).toBeLessThan(1.5);
    const r = handle.width / 2;
    const outside = { x: still.x - r * 0.45, y: still.y - r * 0.45 };
    expect(await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.getAttribute('data-point') ?? null, outside)).toBe('0');
    // Pressed there, outside the picture, the point is taken and dragged.
    await page.mouse.move(outside.x, outside.y);
    await page.mouse.down();
    const target = await spot(page, { x: 0.1, y: 0.1 });
    await page.mouse.move(target.x, target.y, { steps: 6 });
    await page.mouse.up();
    near([(await shown(page))[0]], [{ x: 0.1, y: 0.1 }], 0.01);
    await policy('handles at the edge');
  });

  test('nothing changes while a save is out: every control is unavailable, the line says Saving… after a second, and what is saved is what was sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const zone = await putZone(A, 'Porch', square(0.2, 0.2, 0.3));
    const mask = randomUUID();
    await fixture.api('PUT', '/masks/' + mask, { camera_id: A, name: 'Hedge', applies_to: 'motion', polygon: square(0.6, 0.2, 0.2) } satisfies PutMask, { 'If-None-Match': '*' });
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    // The PUT is held until the test lets it go.
    let release = () => {};
    const held = new Promise<void>((done) => { release = done; });
    await page.route(/\/v0\/(zones|masks)\/[^/?]+$/, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      await held;
      await route.fallback();
    });

    await page.locator(`[data-edit-zone="${zone}"]`).click();
    await page.locator('[data-area-name]').fill('Front porch');
    const sent = zonePut(page);
    await save(page).click();
    expect(((await sent).postDataJSON() as PutZone).name).toBe('Front porch');
    // While it is out: the name, the outline's controls and the classes are unavailable, and the drawing doesn't take a press.
    await expect(page.locator('[data-area-name]')).toBeDisabled();
    await expect(page.locator('[data-area-start-over]')).toBeDisabled();
    await expect(page.locator('[data-area-remove-point]')).toBeDisabled();
    await expect(page.locator('[data-area-class="1"]')).toBeDisabled();
    const before = await shown(page);
    await mouseDrag(page, { x: 0.5, y: 0.5 }, { x: 0.6, y: 0.6 });
    expect(await shown(page)).toEqual(before);
    await expect(page.locator('[data-row-line]')).toHaveText('Saving…', { timeout: 5_000 });
    release();
    await expect(editor(page)).toHaveCount(0);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + zone)).value.value).toMatchObject({ name: 'Front porch', polygon: square(0.2, 0.2, 0.3) });

    // A mask: its Leaves out choice is unavailable while the save is out too.
    let releaseMask = () => {};
    const heldMask = new Promise<void>((done) => { releaseMask = done; });
    await page.unroute(/\/v0\/(zones|masks)\/[^/?]+$/);
    await page.route(/\/v0\/(zones|masks)\/[^/?]+$/, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      await heldMask;
      await route.fallback();
    });
    await page.locator(`[data-edit-mask="${mask}"]`).click();
    await page.locator('[data-area-applies] input[value="motion_and_detection"]').check();
    const maskSent = maskPut(page);
    await save(page).click();
    await maskSent;
    await expect(page.locator('[data-area-applies] input[value="motion"]')).toBeDisabled();
    await expect(page.locator('[data-area-name]')).toBeDisabled();
    releaseMask();
    await expect(editor(page)).toHaveCount(0);
    expect((await fixture.api<Item_for_Mask>('GET', '/masks/' + mask)).value.value.applies_to).toBe('motion_and_detection');
    await policy('a save out');
  });

  test('a create whose answer was lost finds itself: when its zone arrives, it is this editor’s own (no duplicate name), shown as stored, and Try Again works', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const mirror = await holdableMirror(page);
    const policy = await watch(page, [/Failed to load resource/]);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await page.locator('[data-area-name]').fill('Shed');
    for (const p of [{ x: 0.2, y: 0.2 }, { x: 0.6, y: 0.2 }, { x: 0.6, y: 0.6 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();

    // The PUT reaches the server and is made, but its answer is lost; the read after it gets no answer either; and the
    // page hears nothing of the new zone meanwhile.
    mirror.hold();
    let lost = true;
    await page.route(/\/v0\/zones\/[^/?]+$/, async (route) => {
      if (!lost) return route.fallback();
      if (route.request().method() === 'PUT') {
        await route.fetch();
        return route.abort('connectionreset');
      }
      return route.abort('connectionreset');
    });
    const sent = zonePut(page);
    await save(page).click();
    const id = new URL((await sent).url()).pathname.split('/').at(-1)!;
    await expect(page.locator('[data-row-line="bad"]')).toContainText('Couldn’t confirm the change.');
    await expect.poll(async () => (await fixture.api<{ items: { id: string }[] }>('GET', '/zones')).value.items.map((item) => item.id)).toEqual([id]);

    // The zone arrives: it is this editor's own. Its name is no duplicate, and the form shows what the server stored.
    lost = false;
    mirror.release();
    await expect(page.locator(`[data-zone="${id}"]`)).toHaveCount(1);
    await expect(page.locator('[data-area-name-problem]')).toHaveCount(0);
    await expect(page.locator('[data-area-name]')).toHaveValue('Shed');
    // Try Again: nothing differs from what the server has, so the sheet closes, and there is still one zone.
    const puts: string[] = [];
    page.on('request', (request) => { if (request.method() === 'PUT') puts.push(request.url()); });
    await page.locator('[data-row-line-action="try-again"]').click();
    await expect(editor(page)).toHaveCount(0);
    expect(puts).toEqual([]);
    expect((await fixture.api<{ items: { id: string }[] }>('GET', '/zones')).value.items).toHaveLength(1);
    await policy('a create that finds itself');
  });

  test('a review keeps the draft as it was: an open outline stays open, and the server’s outline is drawn whenever the review is open', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.3));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(outlineBody(page)).toHaveCount(1);
    await page.locator('[data-area-start-over]').click();
    const mine = [{ x: 0.5, y: 0.5 }, { x: 0.8, y: 0.5 }, { x: 0.8, y: 0.8 }];
    for (const p of mine) await clickAt(page, p);
    await expect(outlineBody(page)).toHaveCount(0);
    // Renamed on another device: the editor offers the review.
    await fixture.api('PUT', '/zones/' + id, { camera_id: A, name: 'Steps', classes: [], polygon: square(0.2, 0.2, 0.3) } satisfies PutZone, { 'If-Match': '"1"' });
    await page.locator('[data-row-line-action="review"]').click();
    await expect(page.locator('[data-area-review]')).toBeVisible();
    // The server's outline is drawn, dashed, as the review says.
    await expect(page.locator('[data-theirs-outline]')).toHaveCount(1);
    await page.locator('[data-review-take]').click();
    // My outline is as I left it: three points, open, and Save waits for it to be closed.
    near(await shown(page), mine);
    await expect(outlineBody(page)).toHaveCount(0);
    await expect(page.locator('[data-area-close]')).toBeEnabled();
    await expect(save(page)).toBeDisabled();
    await page.locator('[data-area-close]').click();
    await expect(save(page)).toBeEnabled();
    const sent = zonePut(page);
    await save(page).click();
    const put = await sent;
    expect(put.headers()['if-match']).toBe('"2"');
    near((put.postDataJSON() as PutZone).polygon, mine);
    await expect(editor(page)).toHaveCount(0);
    await policy('a review keeps the draft');
  });

  test('focus never leaves the sheet: removing the last point focuses the drawing, and Esc still closes it', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    const focused = (selector: string) => page.evaluate((selector) => !!document.activeElement?.matches(selector), selector);
    await page.locator('[data-add-zone]').click();
    await clickAt(page, { x: 0.4, y: 0.4 });
    await clickAt(page, { x: 0.6, y: 0.4 });
    // Removing a point that has one before it focuses that one.
    await page.locator('[data-point="1"]').focus();
    await page.keyboard.press('Delete');
    expect(await focused('[data-point="0"]')).toBe(true);
    // Removing the last point focuses the drawing.
    await page.keyboard.press('Delete');
    await expect(page.locator('[data-point]')).toHaveCount(0);
    expect(await focused('[data-outline-canvas]')).toBe(true);
    // Nothing is left to discard, so Esc closes the sheet at once.
    await page.keyboard.press('Escape');
    await expect(editor(page)).toHaveCount(0);
    await policy('focus');
  });

  test('an interrupted drag goes back: a second touch’s cancel leaves the first drag going; a lost capture and the window losing focus put the drag back', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.4));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(outlineBody(page)).toHaveCount(1);
    const start = await shown(page);

    // A finger drags point 2; a second finger comes down and is cancelled: the first drag goes on to where it ends.
    const from = await spot(page, start[2]);
    const to = await spot(page, { x: 0.7, y: 0.75 });
    const other = await spot(page, { x: 0.9, y: 0.9 });
    await page.evaluate(({ from, to, other }) => {
      const target = document.querySelector('[data-outline-canvas] svg')!;
      const send = (name: string, id: number, x: number, y: number, buttons: number) => target.dispatchEvent(new PointerEvent(name, {
        pointerId: id, pointerType: 'touch', isPrimary: id === 7, clientX: x, clientY: y, button: 0, buttons, bubbles: true, cancelable: true, composed: true,
      }));
      send('pointerdown', 7, from.x, from.y, 1);
      for (let i = 1; i <= 4; i++) send('pointermove', 7, from.x + ((to.x - from.x) * i) / 8, from.y + ((to.y - from.y) * i) / 8, 1);
      send('pointerdown', 8, other.x, other.y, 1);
      send('pointercancel', 8, other.x, other.y, 0);
      for (let i = 5; i <= 8; i++) send('pointermove', 7, from.x + ((to.x - from.x) * i) / 8, from.y + ((to.y - from.y) * i) / 8, 1);
      send('pointerup', 7, to.x, to.y, 0);
    }, { from, to, other });
    const moved = [start[0], start[1], { x: 0.7, y: 0.75 }, start[3]];
    near(await shown(page), moved, 0.01);
    const now = await shown(page);

    // The mouse drags point 1 and the browser takes its capture away: the drag goes back, and letting go changes nothing.
    await page.evaluate(() => {
      const svg = document.querySelector('[data-outline-canvas] svg')!;
      svg.addEventListener('gotpointercapture', (event) => { (window as Window & { __captured?: number }).__captured = (event as PointerEvent).pointerId; });
    });
    let a = await spot(page, now[1]);
    await page.mouse.move(a.x, a.y);
    await page.mouse.down();
    await page.mouse.move(a.x + 60, a.y + 40, { steps: 5 });
    expect(await shown(page)).not.toEqual(now);
    await page.evaluate(() => {
      const svg = document.querySelector('[data-outline-canvas] svg')!;
      svg.releasePointerCapture((window as Window & { __captured?: number }).__captured ?? 1);
    });
    // The browser tells the page at the pointer's next event.
    await page.mouse.move(a.x + 90, a.y + 60, { steps: 3 });
    await expect.poll(() => shown(page)).toEqual(now);
    await page.mouse.up();
    expect(await shown(page)).toEqual(now);

    // The window loses focus during a drag: the drag goes back.
    a = await spot(page, now[3]);
    await page.mouse.move(a.x, a.y);
    await page.mouse.down();
    await page.mouse.move(a.x + 50, a.y - 30, { steps: 5 });
    expect(await shown(page)).not.toEqual(now);
    await page.evaluate(() => window.dispatchEvent(new FocusEvent('blur')));
    await expect.poll(() => shown(page)).toEqual(now);
    await page.mouse.move(a.x + 80, a.y - 50, { steps: 3 });
    await page.mouse.up();
    expect(await shown(page)).toEqual(now);
    await expect(editor(page)).toBeVisible();
    await policy('interrupted drags');
  });

  test('Unknown is never offered, but a zone that has it shows it, selected, and it can be turned off', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const plain = await putZone(A, 'Lane', square(0.6, 0.6, 0.2), []);
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.3), [0]);
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    // A zone without it: no Unknown chip.
    await page.locator(`[data-edit-zone="${plain}"]`).click();
    await expect(page.locator('[data-area-class="1"]')).toBeVisible();
    await expect(page.locator('[data-area-class="0"]')).toHaveCount(0);
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    // A zone with it: the chip is there, selected.
    await page.locator(`[data-edit-zone="${id}"]`).click();
    const unknown = page.locator('[data-area-class="0"]');
    await expect(unknown).toHaveText('Unknown');
    await expect(unknown).toHaveAttribute('aria-pressed', 'true');
    // Turned off, it isn't offered again in this editor.
    await unknown.click();
    await expect(unknown).toHaveCount(0);
    await page.locator('[data-area-class="1"]').click();
    const sent = zonePut(page);
    await save(page).click();
    expect(((await sent).postDataJSON() as PutZone).classes).toEqual([1]);
    await expect(editor(page)).toHaveCount(0);
    await policy('Unknown');
  });

  test('at 32 masks Add Mask is unavailable and says why, while zones can still be added; another camera’s limit is its own', async ({ context, page }) => {
    test.setTimeout(180_000);
    await clear();
    for (let i = 0; i < 32; i++) {
      await fixture.api('PUT', '/masks/' + randomUUID(), { camera_id: A, name: `Mask ${i + 1}`, applies_to: 'motion',
        polygon: square((i % 8) * 0.12, Math.floor(i / 8) * 0.24, 0.1) } satisfies PutMask, { 'If-None-Match': '*' });
    }
    for (let i = 0; i < 32; i++) await putZone(B, `Zone ${i + 1}`, square((i % 8) * 0.12, Math.floor(i / 8) * 0.24, 0.1));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await expect(page.locator('[data-mask]')).toHaveCount(32);
    await expect(page.locator('[data-add-mask]')).toBeDisabled();
    await expect(page.locator('[data-add-zone]')).toBeEnabled();
    await expect(page.locator('[data-zones-limit]')).toHaveText('This camera has 32 masks, the most it can have. Delete one to add another.');
    // A zone on this camera still goes in: 32 masks and 32 zones on another camera don't count toward its 32 zones.
    await page.locator('[data-add-zone]').click();
    await page.locator('[data-area-name]').fill('Zone 1');
    for (const p of [{ x: 0.2, y: 0.8 }, { x: 0.6, y: 0.8 }, { x: 0.6, y: 0.95 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await expect(page.locator('[data-area-name-problem]')).toHaveCount(0);
    await expect(hint(page)).toHaveAttribute('data-area-problem', 'no');
    const sent = zonePut(page);
    await save(page).click();
    expect(((await sent).postDataJSON() as PutZone).camera_id).toBe(A);
    await expect(editor(page)).toHaveCount(0);

    // The other camera: 32 zones, so Add Zone is unavailable there, and Add Mask isn't (A's masks are A's).
    await cameraPage(page, B);
    await expect(page.locator('[data-zone]')).toHaveCount(32);
    await expect(page.locator('[data-add-zone]')).toBeDisabled();
    await expect(page.locator('[data-add-mask]')).toBeEnabled();
    await expect(page.locator('[data-zones-limit]')).toHaveText('This camera has 32 zones, the most it can have. Delete one to add another.');
    await page.locator('[data-add-mask]').click();
    await page.locator('[data-area-name]').fill('Mask 1');
    for (const p of [{ x: 0.2, y: 0.8 }, { x: 0.6, y: 0.8 }, { x: 0.6, y: 0.95 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await expect(save(page)).toBeEnabled();
    await page.locator('[data-area-cancel]').click();
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    await policy('the 32 masks limit');
    await clear();
  });

  test('a create retried after its answer was lost keeps the changes made since: the sheet stays open as an edit of what was stored, and Save stores them', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const mirror = await holdableMirror(page);
    const policy = await watch(page, [/Failed to load resource/, /status of 412/]);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await page.locator('[data-area-name]').fill('First version');
    for (const p of [{ x: 0.2, y: 0.2 }, { x: 0.6, y: 0.2 }, { x: 0.6, y: 0.6 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();

    // The create reaches the server and is made; its answer and the read after it are lost, and the page hears
    // nothing of the new zone (the mirror is held throughout).
    mirror.hold();
    let lost = true;
    await page.route(/\/v0\/zones\/[^/?]+$/, async (route) => {
      if (!lost) return route.fallback();
      if (route.request().method() === 'PUT') await route.fetch();
      return route.abort('connectionreset');
    });
    const first = zonePut(page);
    await save(page).click();
    const id = new URL((await first).url()).pathname.split('/').at(-1)!;
    await expect(page.locator('[data-row-line="bad"]')).toContainText('Couldn’t confirm the change.');
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value).toMatchObject({ version: 1, value: { name: 'First version' } });

    // Renamed, then Try Again: the same create again (412, the ID is there), and the read finds the first version.
    lost = false;
    await page.locator('[data-area-name]').fill('Second version');
    const again = page.waitForResponse((response) => response.request().method() === 'PUT' && new URL(response.url()).pathname === `/v0/zones/${id}`);
    await page.locator('[data-row-line-action="try-again"]').click();
    const retried = await again;
    expect(retried.request().headers()['if-none-match']).toBe('*');
    expect(retried.status()).toBe(412);
    // The sheet stays open, an edit of what was stored, with the rename kept, and says so.
    await expect(page.locator('[data-row-line]')).toHaveText('Saved the earlier version. Your later changes aren’t saved yet.');
    await expect(editor(page)).toBeVisible();
    await expect(editor(page).getByRole('heading', { name: 'Edit Zone' })).toBeVisible();
    await expect(page.locator('[data-area-name]')).toHaveValue('Second version');
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value).toMatchObject({ version: 1, value: { name: 'First version' } });
    // Save: an edit of version 1, with the rename.
    const edit = zonePut(page);
    await save(page).click();
    const put = await edit;
    expect(put.headers()['if-match']).toBe('"1"');
    expect(put.headers()['if-none-match']).toBeUndefined();
    expect((put.postDataJSON() as PutZone).name).toBe('Second version');
    await expect(editor(page)).toHaveCount(0);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value).toMatchObject({ version: 2, value: { name: 'Second version' } });
    expect((await fixture.api<{ items: unknown[] }>('GET', '/zones')).value.items).toHaveLength(1);
    mirror.release();
    await policy('a retried create keeps later changes');
  });

  test('a late confirmation keeps the changes made since: the sheet stays open as an edit of the confirmed version, and Save stores them', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.3));
    await open(context, page);
    const socket = await droppableSocket(page);
    // The dropped socket is logged by WebKit; the aborted requests by both.
    const policy = await watch(page, [/Failed to load resource/, /^WebSocket connection to .*\/v0\/events.* failed/]);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await page.locator('[data-area-name]').fill('First edit');

    // The edit reaches the server, but the page hears nothing of it until the socket reconnects.
    socket.holdUntilReconnect();
    let lost = true;
    await page.route(new RegExp(`/v0/zones/${id}$`), async (route) => {
      if (!lost) return route.fallback();
      if (route.request().method() === 'PUT') await route.fetch();
      return route.abort('connectionreset');
    });
    const sent = zonePut(page);
    await save(page).click();
    expect((await sent).headers()['if-match']).toBe('"1"');
    await expect(page.locator('[data-row-line="bad"]')).toHaveText('Couldn’t confirm the change.');
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value).toMatchObject({ version: 2, value: { name: 'First edit' } });
    // The form is the person's again: they type another name.
    await expect(page.locator('[data-area-name]')).toBeEnabled();
    await page.locator('[data-area-name]').fill('Second edit');

    // The event socket drops and comes back: the read after it confirms the first edit. The sheet stays open, an edit
    // of version 2, with the second name kept, and says so.
    lost = false;
    const reread = page.waitForResponse((response) => response.request().method() === 'GET' && new URL(response.url()).pathname === `/v0/zones/${id}`);
    await socket.drop();
    socket.restore();
    expect((await reread).status()).toBe(200);
    await expect(page.locator('[data-row-line]')).toHaveText('Saved the earlier version. Your later changes aren’t saved yet.');
    await expect(editor(page)).toBeVisible();
    await expect(page.locator('[data-area-name]')).toHaveValue('Second edit');
    const edit = zonePut(page);
    await save(page).click();
    const put = await edit;
    expect(put.headers()['if-match']).toBe('"2"');
    expect((put.postDataJSON() as PutZone).name).toBe('Second edit');
    await expect(editor(page)).toHaveCount(0);
    expect((await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value).toMatchObject({ version: 3, value: { name: 'Second edit' } });
    await policy('a late confirmation keeps later changes');
  });

  test('a 412 review takes the focus inside the sheet, Esc works there, and when the review ends the focus is on Name', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.3));
    await open(context, page);
    const mirror = await holdableMirror(page);
    const policy = await watch(page, [/status of 412/]);
    await cameraPage(page, A);
    const focusIn = (selector: string) => page.evaluate((selector) => !!document.activeElement?.closest(selector), selector);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    // Changed on another device while the page hears nothing of it.
    mirror.hold();
    await fixture.api('PUT', '/zones/' + id, { camera_id: A, name: 'Steps', classes: [], polygon: square(0.2, 0.2, 0.3) } satisfies PutZone, { 'If-Match': '"1"' });
    // Renamed here and saved with Enter in Name: the 412 opens the review.
    await page.locator('[data-area-name]').fill('Front porch');
    await page.locator('[data-area-name]').press('Enter');
    await expect(page.locator('[data-area-review]')).toBeVisible();
    await expect(page.locator('[data-area-name]')).toBeDisabled();
    // The focus is on the review's first control, inside the sheet.
    await expect.poll(() => focusIn('[data-area-review]')).toBe(true);
    expect(await page.evaluate(() => (document.activeElement as HTMLInputElement | null)?.matches('[data-review-field="name"] input') ?? false)).toBe(true);
    // Esc does what it does in the sheet: something was changed, so it asks first.
    await page.keyboard.press('Escape');
    await expect(page.locator('[data-area-discard]')).toBeVisible();
    await expect(editor(page)).toBeVisible();
    // The review ends (Use These, from the keyboard): the focus is on Name, which can be typed in again.
    await page.locator('[data-review-take]').focus();
    await page.keyboard.press('Enter');
    await expect(page.locator('[data-area-review]')).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => !!document.activeElement?.matches('[data-area-name]'))).toBe(true);
    await expect(page.locator('[data-area-name]')).toBeEnabled();
    await page.keyboard.press('End');
    await page.keyboard.type(' steps');
    await expect(page.locator('[data-area-name]')).toHaveValue('Front porch steps');
    const sent = zonePut(page);
    await page.keyboard.press('Enter');
    expect((await sent).headers()['if-match']).toBe('"2"');
    await expect(editor(page)).toHaveCount(0);
    mirror.release();
    await policy('the review’s focus');
  });

  test('a cancelled drag from an edge’s + puts the selection back with the points: Remove Point then removes the point chosen before', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    const id = await putZone(A, 'Porch', square(0.2, 0.2, 0.4));
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(outlineBody(page)).toHaveCount(1);
    const start = await shown(page);
    const isSelected = (index: number) => page.locator(`[data-point="${index}"]`).evaluate((point) => point.classList.contains('selected'));
    // Point 4 chosen (pressed and let go where it is).
    await clickAt(page, start[3]);
    expect(await isSelected(3)).toBe(true);
    // The + between points 1 and 2 pressed and dragged: a new point 2, chosen.
    const plus = await spot(page, { x: (start[0].x + start[1].x) / 2, y: start[0].y });
    await page.mouse.move(plus.x, plus.y);
    await page.mouse.down();
    await page.mouse.move(plus.x + 20, plus.y - 40, { steps: 5 });
    expect(await shown(page)).toHaveLength(5);
    expect(await isSelected(1)).toBe(true);
    // The window loses the focus: the drag goes back, points and selection alike.
    await page.evaluate(() => window.dispatchEvent(new FocusEvent('blur')));
    await expect.poll(() => shown(page)).toEqual(start);
    await page.mouse.up();
    expect(await isSelected(3)).toBe(true);
    expect(await isSelected(1)).toBe(false);
    // Remove Point removes point 4, the one chosen before the drag.
    await page.locator('[data-area-remove-point]').click();
    expect(await shown(page)).toEqual(start.slice(0, 3));
    await policy('a cancelled drag’s selection');
  });

  test('Watch for left objects switch saves on create and edit, shows its help line, and reviews conflicts', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await expect(editor(page)).toBeVisible();

    const toggle = page.getByRole('switch', { name: 'Watch for left objects' });
    await expect(toggle).toBeVisible();
    await expect(toggle).not.toBeChecked();
    await expect(editor(page)).toContainText('Notices something left in this zone, or taken away, after it stays still for 30 seconds.');

    await page.locator('[data-area-name]').fill('Porch');
    for (const p of [{ x: 0.2, y: 0.2 }, { x: 0.6, y: 0.2 }, { x: 0.6, y: 0.6 }, { x: 0.2, y: 0.6 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await toggle.click();
    await expect(toggle).toBeChecked();

    const created = zonePut(page);
    await save(page).click();
    const put = await created;
    const body = put.postDataJSON() as PutZone;
    expect(body.left_objects).toBe(true);
    const id = new URL(put.url()).pathname.split('/').at(-1)!;
    await expect(editor(page)).toHaveCount(0);
    await expect(page.locator(`[data-zone="${id}"]`)).toContainText('left objects');

    // Re-open, confirm it is checked, turn it off, and verify the server stores false.
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(toggle).toBeChecked();
    await toggle.click();
    await expect(toggle).not.toBeChecked();
    const updated = zonePut(page);
    await save(page).click();
    expect(((await updated).postDataJSON() as PutZone).left_objects).toBe(false);
    await expect(editor(page)).toHaveCount(0);
    await expect.poll(async () => (await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value.value.left_objects).toBe(false);
    await expect(page.locator(`[data-zone="${id}"]`)).not.toContainText('left objects');

    // Conflict when another device flips left_objects while the editor is open.
    await page.locator(`[data-edit-zone="${id}"]`).click();
    await expect(toggle).not.toBeChecked();
    await page.locator('[data-area-name]').fill('Front porch');
    const stored = (await fixture.api<Item_for_Zone>('GET', '/zones/' + id)).value;
    await fixture.api('PUT', '/zones/' + id, {
      camera_id: A,
      name: stored.value.name,
      polygon: stored.value.polygon,
      classes: stored.value.classes ?? [],
      left_objects: true,
    } satisfies PutZone, { 'If-Match': `"${stored.version}"` });
    await expect(page.locator('[data-row-line]')).toContainText('Changed on another device while you were editing.');
    await page.locator('[data-row-line-action="review"]').click();
    await expect(page.locator('[data-review-field="left_objects"]')).toContainText('Theirs: on');
    await expect(page.locator('[data-review-field="left_objects"]')).toContainText('Yours: off');
    await page.locator('[data-review-field="left_objects"] input[value="theirs"]').check();
    await page.locator('[data-review-take]').click();
    await expect(toggle).toBeChecked();
    await page.locator('[data-area-cancel]').click();
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);
    await policy('left objects switch');
  });

  test('without incidents.left_objects, the switch is hidden and left_objects is not sent', async ({ context, page }) => {
    test.setTimeout(120_000);
    await clear();
    await open(context, page);
    await page.route('**/v0/info', async (route) => {
      const response = await route.fetch();
      const info = await response.json() as { capabilities: string[] };
      await route.fulfill({ response, json: { ...info, capabilities: info.capabilities.filter((each) => each !== 'incidents.left_objects') } });
    });
    const policy = await watch(page);
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await expect(editor(page)).toBeVisible();
    await expect(page.locator('[data-area-left-objects]')).toHaveCount(0);
    await expect(page.getByRole('switch', { name: 'Watch for left objects' })).toHaveCount(0);

    await page.locator('[data-area-name]').fill('Drive');
    for (const p of [{ x: 0.2, y: 0.2 }, { x: 0.6, y: 0.2 }, { x: 0.6, y: 0.6 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    const sent = zonePut(page);
    await save(page).click();
    const body = (await sent).postDataJSON() as Record<string, unknown>;
    expect('left_objects' in body).toBe(false);
    await expect(editor(page)).toHaveCount(0);
    await policy('left objects hidden without capability');
  });

  test('screenshots, over the sample yard', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_ZONES_SHOTS || browserName !== 'chromium', 'Only with SW_ZONES_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await clear();
    // On Camera 2's picture, the front yard: the lawn right of the path, the gate for people, and the neighbours'
    // houses beyond the fence masked out of motion.
    await putZone(B, 'Lawn', [{ x: 0.58, y: 0.47 }, { x: 0.69, y: 0.5 }, { x: 0.98, y: 0.74 }, { x: 0.98, y: 0.86 }, { x: 0.72, y: 0.97 }, { x: 0.53, y: 0.97 }], []);
    await putZone(B, 'Gate', [{ x: 0.49, y: 0.32 }, { x: 0.59, y: 0.32 }, { x: 0.59, y: 0.43 }, { x: 0.49, y: 0.43 }], [1]);
    const mask = randomUUID();
    await fixture.api('PUT', '/masks/' + mask, { camera_id: B, name: 'Neighbours', applies_to: 'motion',
      polygon: [{ x: 0.36, y: 0.12 }, { x: 0.88, y: 0.12 }, { x: 0.88, y: 0.33 }, { x: 0.36, y: 0.33 }] } satisfies PutMask, { 'If-None-Match': '*' });
    await open(context, page);
    // Routed after open()'s generated still, so these answer first: the sample scenes, by camera.
    const served = await routeSampleStills(context, { [A]: 'carport-person', [B]: 'yard' }, 'yard');
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const shots = join(root, 'web/test-results/shots/ui-sw6');
    await mkdir(shots, { recursive: true });
    /** The path from the gate down to the bottom of the picture. */
    const PATH: Point[] = [{ x: 0.505, y: 0.455 }, { x: 0.57, y: 0.455 }, { x: 0.52, y: 0.97 }, { x: 0.24, y: 0.97 }];
    const take = async (name: string) => {
      await page.waitForTimeout(300);
      // Every picture on the page, the editor's and the camera page's behind it, is Camera 2's yard, decoded.
      await expectSampleStills(page, served, { [B]: 'yard' });
      await writeFile(join(shots, name), await page.screenshot());
    };

    // A zone being drawn: four points placed, not closed yet; the other zones and the mask faint.
    await cameraPage(page, B);
    await page.locator('[data-add-zone]').click();
    await expect(editor(page).locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
    await page.locator('[data-area-name]').fill('Path');
    for (const p of PATH) await clickAt(page, p);
    await page.locator('[data-area-class="1"]').click();
    await take('editor-zone-drawing.png');

    // The limit message for crossing edges: the outline closed with two points swapped.
    await page.locator('[data-area-start-over]').click();
    for (const p of [PATH[0], PATH[2], PATH[1], PATH[3]]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await expect.poll(async () => (await marked(page)).length).toBeGreaterThan(0);
    await take('editor-crossing.png');
    await page.locator('[data-area-cancel]').click();
    await page.locator('[data-area-cancel]').click();
    await expect(editor(page)).toHaveCount(0);

    // A mask being edited: a point moved and selected.
    await page.locator(`[data-edit-mask="${mask}"]`).click();
    await expect(editor(page).locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
    await mouseDrag(page, { x: 0.36, y: 0.33 }, { x: 0.3, y: 0.38 });
    await take('editor-mask-editing.png');
    await page.locator('[data-area-cancel]').click();
    await page.locator('[data-area-cancel]').click();

    // On a phone, in portrait: the editor is a bottom sheet.
    await page.setViewportSize({ width: 390, height: 844 });
    await cameraPage(page, B);
    await page.locator('[data-add-zone]').click();
    await expect(editor(page).locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
    await page.locator('[data-area-name]').fill('Path');
    for (const p of PATH) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    await page.locator('[data-area-name]').blur();
    await take('editor-phone.png');
  });
  test('screenshots, over a generated still: a refusal with its reason', async ({ context, page, browserName }) => {
    test.skip(!process.env.SW_REFUSAL_SHOTS || browserName !== 'chromium', 'Only with SW_REFUSAL_SHOTS=1, in Chrome.');
    test.setTimeout(120_000);
    await clear();
    await putZone(A, 'Front door', [{ x: 0.62, y: 0.42 }, { x: 0.74, y: 0.42 }, { x: 0.74, y: 0.62 }, { x: 0.62, y: 0.62 }], [1]);
    await open(context, page);
    await page.routeWebSocket(/\/v0\/media/, () => {});
    const mirror = await holdableMirror(page);
    const shots = join(root, 'web/test-results/shots/ui-ss11');
    await mkdir(shots, { recursive: true });
    await cameraPage(page, A);
    await page.locator('[data-add-zone]').click();
    await expect(editor(page).locator('[data-camera-still]')).toHaveAttribute('data-camera-still', 'picture');
    for (const p of [{ x: 0.42, y: 0.4 }, { x: 0.58, y: 0.4 }, { x: 0.8, y: 0.97 }, { x: 0.22, y: 0.97 }]) await clickAt(page, p);
    await page.locator('[data-area-close]').click();
    // A name another device gave a zone while this page heard nothing of it: only the server can refuse it.
    mirror.hold();
    await putZone(A, 'Driveway', [{ x: 0.05, y: 0.05 }, { x: 0.2, y: 0.05 }, { x: 0.2, y: 0.2 }]);
    await page.locator('[data-area-name]').fill('Driveway');
    await save(page).click();
    await expect(page.locator('[data-row-line="bad"]')).toContainText('The server didn’t accept this zone');
    await page.locator('[data-area-name]').blur();
    // Just after the fixture starts, its storage is degraded until the first look at its drive answers.
    await expect(page.locator('nav[data-settings-nav] a[data-settings-link="storage"] [data-attention-dot]')).toHaveCount(0, { timeout: 30_000 });
    await page.waitForTimeout(300);
    await writeFile(join(shots, 'zone-refused-reason.png'), await page.screenshot());
    mirror.release();
  });
});
