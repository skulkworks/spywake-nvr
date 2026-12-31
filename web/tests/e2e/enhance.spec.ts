import { expect, test, type Cookie, type Page } from '@playwright/test';
import type { Info } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Enhance over a paused recording, against a server that has the model. Without it (SW_ENHANCE_PACKAGE names a
// package made by tools/models/fetch.sh), only its absence is checked. The camera sends a synthetic clip; nothing here looks at what the pictures show, only where
// they are drawn and what is said and saved.

type Box = { x: number; y: number; width: number; height: number };
const button = (page: Page) => page.locator('[data-enhance-button]');
const enlarged = (page: Page) => page.locator('[data-enhanced-picture]');
const screen = (page: Page) => page.locator('[data-camera-screen]');

test.describe('enhance', () => {
  let fixture: RecorderFixture;
  let cookie: Cookie;
  let has = false;

  test.beforeAll(async () => {
    test.setTimeout(120_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { timedStills: false, analysis: true });
    cookie = await fixture.sessionCookie();
    has = (await fixture.api<Info>('GET', '/info')).value.capabilities.includes('cameras.enhance');
    if (process.env.SW_ENHANCE_PACKAGE) expect(has, 'the model it was given').toBe(true);
    // Some recording to go back to.
    await new Promise((done) => setTimeout(done, 12_000));
  });
  test.afterAll(async () => { await fixture?.close(); });

  test('a zoomed, paused recording has it, and it goes with the moment and the part', async ({ browser }) => {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1280, height: 860 } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    const now = (await fixture.api<Info>('GET', '/info')).value.now_us;
    await page.goto(`${fixture.origin}/camera/${fixture.cameras[0]!.id}?t=${now - 6_000_000}`);
    await expect(page.locator('[data-recorded-canvas].shown')).toBeVisible({ timeout: 30_000 });
    if (await screen(page).getAttribute('data-playback') !== 'paused') await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused');
    // Not zoomed: not offered.
    await expect(button(page)).toHaveCount(0);

    const canvas = (await page.locator('[data-recorded-canvas]').boundingBox())!;
    await page.mouse.move(canvas.x + canvas.width * 0.3, canvas.y + canvas.height * 0.3);
    await page.mouse.down();
    await page.mouse.move(canvas.x + canvas.width * 0.5, canvas.y + canvas.height * 0.5, { steps: 6 });
    await page.mouse.up();
    await expect(page.locator('[data-zoom-reset]')).toBeVisible();
    if (!has) return expect(button(page)).toHaveCount(0);

    await button(page).click();
    await expect(enlarged(page)).toBeVisible({ timeout: 30_000 });
    await expect(button(page)).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-enhance-note="on"]')).toContainText('Enhanced');
    // It covers the picture it was made from, reaching past it by less than two of the recording's pixels.
    const over = (await enlarged(page).boundingBox())!, under = (await page.locator('[data-recorded-canvas]').boundingBox())!;
    const past = (a: Box, b: Box) => [b.x - a.x, b.y - a.y, a.x + a.width - b.x - b.width, a.y + a.height - b.y - b.height];
    // Four of its pixels are one of the recording's.
    const recorded = over.width / (await enlarged(page).evaluate((it) => (it as HTMLCanvasElement).width / 4));
    for (const edge of past(over, under)) {
      expect(edge).toBeGreaterThan(-0.5);
      expect(edge).toBeLessThan(2 * recorded + 0.5);
    }

    const saved = page.waitForEvent('download');
    await page.keyboard.press('s');
    const download = await saved;
    expect(download.suggestedFilename()).toMatch(/ Enhanced\.png$/);
    await download.cancel();

    // 30 December 2026: the chip switches to the original and back at once, in place, and what saves is what shows.
    const compare = page.locator('[data-enhance-chip="compare"]'), save = page.locator('[data-enhance-chip="save"]');
    const asks: string[] = [];
    page.on('request', (request) => { if (request.url().includes('/enhanced?')) asks.push(request.url()); });
    const place = (await compare.boundingBox())!, zoomed = await page.locator('[data-zoom-reset]').textContent();
    expect((await save.boundingBox())!.x).toBeGreaterThan(place.x + place.width);
    for (const original of [true, false, true]) {
      await page.mouse.click(place.x + place.width / 2, place.y + place.height / 2);
      await expect(enlarged(page)).toBeVisible({ visible: !original });
      await expect(compare).toHaveAccessibleName(original ? 'Show the enhanced picture' : 'Show the original');
      expect(await compare.boundingBox()).toEqual(place);
    }
    await expect(button(page)).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('[data-recorded-canvas]')).toBeVisible();
    const plain = page.waitForEvent('download');
    await save.click();
    expect((await plain).suggestedFilename()).toMatch(/\d\.png$/);
    await (await plain).cancel();
    await page.keyboard.press('o');
    await expect(enlarged(page)).toBeVisible();
    const again = page.waitForEvent('download');
    await save.click();
    expect((await again).suggestedFilename()).toMatch(/ Enhanced\.png$/);
    await (await again).cancel();
    expect([asks, await page.locator('[data-zoom-reset]').textContent()]).toEqual([[], zoomed]);

    // Pressed again, stepped, or moved, the recorded picture is back.
    await button(page).click();
    await expect(enlarged(page)).toHaveCount(0);
    await button(page).click();
    await expect(enlarged(page)).toBeVisible({ timeout: 30_000 });
    await page.keyboard.press(',');
    await expect(enlarged(page)).toHaveCount(0);
    await expect(button(page)).toHaveAttribute('aria-pressed', 'false');
    await button(page).click();
    await expect(enlarged(page)).toBeVisible({ timeout: 30_000 });
    await page.mouse.move(canvas.x + canvas.width / 2, canvas.y + canvas.height / 2);
    await page.mouse.wheel(0, 40);
    await expect(enlarged(page)).toHaveCount(0);

    // An area searched on it: the outline is drawn and moved over the enhanced picture, which stays, though the first one opens
    // the timeline and leaves the picture less room. Esc ends Enhance first, then the search.
    await button(page).click();
    await expect(enlarged(page)).toBeVisible({ timeout: 30_000 });
    await enlarged(page).evaluate((it) => {
      const gone = window as Window & { swTestGone?: number };
      gone.swTestGone = 0;
      new MutationObserver(() => { if (!document.querySelector('[data-enhanced-picture]')) gone.swTestGone! += 1; }).observe(document.body, { childList: true, subtree: true });
    });
    const outline = page.locator('[data-area-outline]'), corner = page.locator('[data-area-corner="0"]');
    const drag = async (from: Box, dx: number, dy: number) => {
      const x = from.x + from.width / 2, y = from.y + from.height / 2;
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x + dx, y + dy, { steps: 4 });
      await page.mouse.up();
    };
    await page.locator('[data-area-button]').click();
    await drag((await page.locator('[data-recorded-canvas]').boundingBox())!, 90, 60);
    await expect(outline).toHaveCount(1);
    await page.waitForTimeout(1_000);
    const drawn = await outline.getAttribute('data-points');
    await drag((await corner.boundingBox())!, -30, -20);
    await expect(outline).not.toHaveAttribute('data-points', drawn!);
    await expect(enlarged(page)).toBeVisible();
    expect(await page.evaluate(() => (window as Window & { swTestGone?: number }).swTestGone), 'never without it').toBe(0);
    // Neither takes the pointer, so they are made to for a moment, to be asked which one is over the other.
    expect(await corner.evaluate((it) => {
      const box = it.getBoundingClientRect(), both = [it as HTMLElement, document.querySelector<HTMLElement>('[data-enhanced-picture]')!];
      for (const one of both) one.style.pointerEvents = 'auto';
      const at = document.elementsFromPoint(box.x + box.width / 2, box.y + box.height / 2);
      for (const one of both) one.style.pointerEvents = '';
      return both.map((one) => at.indexOf(one));
    }).then(([outlined, picture]) => outlined >= 0 && outlined < picture), 'the outline is over the enhanced picture').toBe(true);
    await page.keyboard.press('Escape');
    await expect(enlarged(page)).toHaveCount(0);
    await expect(outline).toHaveCount(1);
    await page.keyboard.press('Escape');
    await expect(outline).toHaveCount(0);
    await page.keyboard.press('Space');
    await expect(button(page)).toHaveCount(0);
    await context.close();
  });

  // 30 December 2026: a camera that keeps 4K only around events, paused from live, gave way to the small stream's picture.
  test('paused from live without a 4K recording, the live picture stays, and can be enhanced', async ({ browser }) => {
    await fixture.setRecordingMode(0, 'off', 'continuous');
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1280, height: 860 } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();
    const sent: { type: string | null; empty: boolean; answer: Promise<Record<string, string> | undefined> }[] = [];
    page.on('request', (request) => {
      if (request.method() === 'POST' && request.url().includes('/enhanced?')) {
        sent.push({ type: request.headers()['content-type'] ?? null, empty: !request.postDataBuffer()?.length, answer: request.response().then((response) => response?.headers()) });
      }
    });
    await page.goto(`${fixture.origin}/camera/${fixture.cameras[0]!.id}`);
    const live = page.locator('[data-live-canvas].shown'), recorded = page.locator('[data-recorded-canvas].shown');
    await expect(live).toBeVisible({ timeout: 30_000 });
    // The page knows of the recording that stopped, and has the main stream on the screen.
    await page.waitForTimeout(3_000);
    await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'held');
    const at = await screen(page).getAttribute('data-picture-us');
    // Its place in the recording is found under it.
    await expect(screen(page)).toHaveAttribute('data-playback', 'paused', { timeout: 15_000 });
    await expect(live).toBeVisible();
    await expect(recorded).toHaveCount(0);
    await expect(screen(page)).toHaveAttribute('data-picture-us', at!);
    // Snapshot saves it, at its own size.
    const saved = page.waitForEvent('download');
    await page.keyboard.press('s');
    await (await saved).cancel();

    const canvas = (await live.boundingBox())!;
    await page.mouse.move(canvas.x + canvas.width * 0.3, canvas.y + canvas.height * 0.3);
    await page.mouse.down();
    await page.mouse.move(canvas.x + canvas.width * 0.5, canvas.y + canvas.height * 0.5, { steps: 6 });
    await page.mouse.up();
    await expect(page.locator('[data-zoom-reset]')).toBeVisible();
    if (has) {
      await button(page).click();
      await expect(enlarged(page)).toBeVisible({ timeout: 30_000 });
      // An empty one first, whether the server has its model, and then the part, once.
      expect(sent.map(({ type, empty }) => [type, empty])).toEqual([['image/jpeg', true], ['image/jpeg', false]]);
      const answer = (await sent[1]!.answer)!;
      expect(answer['x-picture-stream']).toBe('main');
      expect(Number(answer['x-picture-us'])).toBe(Number(at));
    } else await expect(button(page)).toHaveCount(0);

    // A step goes on from the recording.
    await page.keyboard.press(',');
    await expect(enlarged(page)).toHaveCount(0);
    await expect(recorded).toBeVisible();
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'recorded');

    // Nothing recorded at all: it stays too, and Space goes on live.
    await fixture.setRecordingMode(0, 'off');
    await page.locator('[data-picture-go-live]').click();
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'live');
    await page.waitForTimeout(3_000);
    await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-playback', 'gap', { timeout: 15_000 });
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'held');
    await page.keyboard.press('Space');
    await expect(screen(page)).toHaveAttribute('data-picture-kind', 'live');
    const drawn = await screen(page).getAttribute('data-playback');
    expect(drawn).toBe('live');
    await context.close();
  });
});
