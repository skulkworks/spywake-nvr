// The brand: every icon index.html links is served by the embedded build from /assets/ with its type and the
// exact bytes of its file (the small mark's at 16 and 24 px, brand/Small/, the full icon's from 32 px, brand/Web/), and the
// full ship is drawn beside the name on the sign-in screen and in the top bar.
//
// The screenshots (only with SW_BRAND_SHOTS=before or after, in Chrome) show the app built from
// SW_BRAND_BUNDLE (a test build's folder, `web/dist` when unset) at 1280×800: each document and file under /assets/
// is answered from that folder with the server's own headers, so the same server shows the app before and after a
// change. The pictures are the fixture's generated test patterns, with scripted detections over them.
import { mkdir, readFile } from 'node:fs/promises';
import { extname, join, resolve, sep } from 'node:path';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

/** Each linked icon, in the order index.html links them, and the file it must be byte for byte. */
const LINKED: readonly (readonly [string, string])[] = [
  ['icon favicon.ico', 'web/src/assets/brand/favicon.ico'],
  ['icon favicon-32.png', 'brand/Web/favicon-32.png'],
  ['icon favicon-24.png', 'brand/Small/Web/favicon-24.png'],
  ['icon favicon-16.png', 'brand/Small/Web/favicon-16.png'],
  ['icon icon-192.png', 'brand/Web/icon-192.png'],
  ['icon icon-512.png', 'brand/Web/icon-512.png'],
  ['apple-touch-icon apple-touch-icon.png', 'brand/Web/apple-touch-icon.png'],
];
const TYPES: Record<string, string> = {
  '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.svg': 'image/svg+xml', '.png': 'image/png',
  '.ico': 'image/x-icon', '.webp': 'image/webp', '.woff2': 'font/woff2', '.json': 'application/json',
};
/** A fingerprinted file's name in brand/: `/assets/favicon-32-DUqLvHKb.png` is `favicon-32.png`. */
const brandName = (href: string) => href.replace(/^\/assets\//, '').replace(/-[\w-]{8}(\.\w+)$/, '$1');

test.describe('the brand icons', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    fixture = await RecorderFixture.start(0);
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test('every linked icon is a file under /assets/ with its type and the bytes of the brand file', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await page.goto(fixture.origin + '/sign-in');
    const links = await page.evaluate(() => [...document.querySelectorAll<HTMLLinkElement>('link[rel="icon"], link[rel="apple-touch-icon"]')]
      .map((link) => ({ rel: link.rel, href: link.getAttribute('href') ?? '' })));
    expect(links.map(({ rel, href }) => `${rel} ${brandName(href)}`)).toEqual(LINKED.map(([name]) => name));
    for (const [i, { href }] of links.entries()) {
      expect(href, href).toMatch(/^\/assets\/[\w-]+-[\w-]{8}\.(ico|png)$/);
      const response = await page.request.get(fixture.origin + href);
      expect(response.status(), href).toBe(200);
      expect(response.headers()['content-type'], href).toBe(TYPES[extname(href)]);
      expect(Buffer.compare(await response.body(), await readFile(join(root, LINKED[i][1]))), href).toBe(0);
    }
    // Nothing at the root: the server has only the entry document and /assets/.
    expect((await page.request.get(fixture.origin + '/favicon.ico')).status()).toBe(404);
  });

  test('the ship beside the name is drawn at 20 px on the sign-in screen and in the top bar', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    const drawn = async (where: string) => {
      const mark = page.locator('header.topbar .brand [data-brand-mark]');
      await expect(mark, where).toBeVisible();
      await expect.poll(() => mark.evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth > 0), { message: where }).toBe(true);
      expect(await mark.boundingBox(), where).toMatchObject({ width: 20, height: 20 });
      const src = await mark.getAttribute('src');
      expect(src, where).toMatch(/^\/assets\/Spywake-Color-[\w-]{8}\.svg$/);
      const response = await page.request.get(fixture.origin + src);
      expect(response.status(), where).toBe(200);
      expect(response.headers()['content-type'], where).toBe('image/svg+xml');
      expect(Buffer.compare(await response.body(), await readFile(join(root, 'brand/Spywake-Color.svg'))), where).toBe(0);
    };
    await page.goto(fixture.origin + '/sign-in');
    await drawn('sign-in');
    await context.addCookies([admin]);
    await page.goto(fixture.origin + '/settings/device');
    await drawn('signed in');
  });
});

test.describe('the brand screenshots', () => {
  const when = process.env.SW_BRAND_SHOTS;
  test.skip(({ browserName }) => (when !== 'before' && when !== 'after') || browserName !== 'chromium', 'Only with SW_BRAND_SHOTS=before or after, in Chrome.');

  let fixture: RecorderFixture;
  let admin: Cookie;
  const shots = join(root, 'web/test-results/shots/brand1');
  const bundle = resolve(process.env.SW_BRAND_BUNDLE ?? join(root, 'web/dist'));

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(4, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  /** Answers every document and file under /assets/ from the bundle, with the server's headers for the document. */
  async function serveBundle(context: BrowserContext) {
    // Given the bundle, the loopback rules also grant Chrome the local network permission a fulfilled document needs.
    await useLoopbackApp(context, fixture.origin, bundle);
    await context.route('**/*', async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      if (request.resourceType() === 'document') {
        const real = await route.fetch();
        await route.fulfill({ response: real, body: await readFile(join(bundle, 'index.html')) });
        return;
      }
      if (!url.pathname.startsWith('/assets/')) return route.fallback();
      const file = resolve(bundle, '.' + decodeURIComponent(url.pathname));
      if (!file.startsWith(bundle + sep)) return route.fulfill({ status: 404 });
      try {
        await route.fulfill({ status: 200, body: await readFile(file), contentType: TYPES[extname(file)], headers: { 'X-Content-Type-Options': 'nosniff' } });
      } catch { await route.fulfill({ status: 404 }); }
    });
  }

  async function shot(page: Page, name: string) {
    await mkdir(shots, { recursive: true });
    await page.screenshot({ path: join(shots, `${when}-${name}.png`) });
  }

  test('saves the screens before or after the brand colours', async ({ browser }) => {
    test.setTimeout(300_000);
    const open = async (signedIn: boolean, deviceScaleFactor = 1) => {
      const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1280, height: 800 }, deviceScaleFactor });
      await serveBundle(context);
      if (signedIn) await context.addCookies([admin]);
      return { context, page: await context.newPage() };
    };

    // A person and a car crossing every camera's test pattern for two minutes, so tiles light, boxes are drawn and the
    // Events list has rows.
    const now = (await fixture.api<{ now_us: number }>('GET', '/info')).value.now_us;
    await fixture.scriptAnalysis([
      { from_us: now + 1_000_000, to_us: now + 120_000_000, from: [0.12, 0.3, 0.14, 0.4], to: [0.6, 0.3, 0.14, 0.4] },
      { from_us: now + 1_000_000, to_us: now + 120_000_000, from: [0.55, 0.55, 0.3, 0.25], to: [0.15, 0.55, 0.3, 0.25], class: 2 },
    ]);

    const signedOut = await open(false);
    await signedOut.page.goto(fixture.origin + '/sign-in');
    await expect(signedOut.page.getByRole('button', { name: 'Sign in' })).toBeVisible();
    await signedOut.page.waitForTimeout(500);
    await shot(signedOut.page, 'sign-in');
    // The favicons the document links, as served: at their size on a dark and a light tab, and enlarged pixel for pixel.
    const icons: { size: number; data: string }[] = [];
    for (const { href, sizes } of await signedOut.page.evaluate(() => [...document.querySelectorAll<HTMLLinkElement>('link[rel="icon"][type="image/png"]')]
      .map((link) => ({ href: link.getAttribute('href') ?? '', sizes: link.getAttribute('sizes') ?? '' })))) {
      const size = Number(sizes.split('x')[0]);
      if (size >= 40) continue;
      const body = await signedOut.page.request.get(fixture.origin + href);
      icons.push({ size, data: `data:image/png;base64,${(await body.body()).toString('base64')}` });
    }
    icons.sort((x, y) => x.size - y.size);
    const sheet = await browser.newContext({ viewport: { width: 520, height: 260 } });
    const sheetPage = await sheet.newPage();
    const tab = (background: string, ink: string) => `<div style="display:flex;gap:28px;align-items:center;background:${background};color:${ink};padding:14px 18px">${
      icons.map(({ size, data }) => `<span style="display:inline-flex;gap:8px;align-items:center"><img src="${data}" width="${size}" height="${size}">${size} px</span>`).join('') || 'No icon linked: the browser draws its own'}</div>`;
    await sheetPage.setContent(`<body style="margin:0;font:13px -apple-system,system-ui;background:#0B0C0E">${tab('#202124', '#E8EAED')}${tab('#F1F3F4', '#202124')}
      <div style="display:flex;gap:24px;align-items:flex-end;padding:14px 18px">${icons.map(({ size, data }) => `<img src="${data}" width="${size * 4}" height="${size * 4}" style="image-rendering:pixelated">`).join('')}</div></body>`);
    await mkdir(shots, { recursive: true });
    await sheetPage.screenshot({ path: join(shots, `${when}-favicons.png`) });
    await sheet.close();
    await signedOut.context.close();

    // The brand beside the name at twice the size, as a Retina screen draws it.
    const retina = await open(false, 2);
    await retina.page.goto(fixture.origin + '/sign-in');
    await expect(retina.page.locator('header.topbar .brand')).toBeVisible();
    await retina.page.waitForTimeout(500);
    await mkdir(shots, { recursive: true });
    await retina.page.screenshot({ path: join(shots, `${when}-brand-2x.png`), clip: { x: 0, y: 0, width: 200, height: 44 } });
    await retina.context.close();

    const { context, page } = await open(true);
    await page.goto(fixture.origin + '/');
    await expect(page.locator('a.tile')).toHaveCount(4);
    for (const tile of await page.locator('a.tile').all()) await expect(tile).toHaveAttribute('data-tone', 'live', { timeout: 30_000 });
    await page.waitForTimeout(4_000);
    // The second tile has keyboard focus, so the accent's ring is in the picture.
    await page.mouse.move(1, 1);
    await page.locator('a.tile').nth(1).focus();
    await page.keyboard.press('Shift');
    await page.waitForTimeout(500);
    await shot(page, 'grid');

    await page.goto(`${fixture.origin}/camera/${fixture.cameras[0].id}`);
    await expect(page.locator('[data-camera-screen]')).toHaveAttribute('data-live', 'true', { timeout: 20_000 });
    await page.waitForTimeout(3_000);
    await page.mouse.move(640, 300);
    await page.waitForTimeout(600);
    await shot(page, 'camera');

    await page.goto(`${fixture.origin}/settings/cameras`);
    await expect(page.locator('[data-settings-page="cameras"] [data-state-words]').first()).toHaveText('Live', { timeout: 20_000 });
    await page.waitForTimeout(1_500);
    await shot(page, 'settings-cameras');

    await page.goto(`${fixture.origin}/settings/viewing`);
    await expect(page.locator('[data-settings-page="viewing"] [data-viewing-example] [data-viewing-camera]')).toHaveAttribute('data-example-picture', 'painted', { timeout: 20_000 });
    await page.waitForTimeout(800);
    await shot(page, 'settings-viewing');

    await page.goto(`${fixture.origin}/events`);
    await expect(page.locator('[data-events-browser] [data-event-row]').first()).toBeVisible({ timeout: 60_000 });
    await page.waitForTimeout(2_500);
    await shot(page, 'events');
    await context.close();
    await fixture.scriptAnalysis([]);
  });
});
