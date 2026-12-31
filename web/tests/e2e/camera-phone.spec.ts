import { randomUUID } from 'node:crypto';
import { mkdir, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { chromium, expect, test, type Browser, type Cookie, type Page } from '@playwright/test';
import type { IncidentItem, IncidentPage, Info, Item_for_Camera } from '../../src/lib/sw/api';
import { chromeLaunchOptions } from '../../playwright.config';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

// Phone-portrait camera screen fit, events drawer fallback, and Home Screen manifest, against a loopback
// fixture server with simulated test-pattern cameras. Every context goes through useLoopbackApp before its first page.
// Screenshots are taken only of the fixture's generated test patterns when SW_CAMERA_PHONE_SHOTS=1 in Chrome.

const S = 1_000_000;
const MIN = 60 * S;
const HOUR = 60 * MIN;

type TestWindow = Window & {
  swCameraPicture?: () => { stats: { drawn: number } | null; stream: string | null };
  swCameraTimeline?: () => { view: { spanUs: number }; live: boolean; events: { listRows: number; newEventCount: number } };
  __cspViolations?: string[];
};

const screen = (page: Page) => page.locator('[data-camera-screen]');

async function drawing(page: Page) {
  await expect.poll(
    () => page.evaluate(() => (window as TestWindow).swCameraPicture?.().stats?.drawn ?? 0),
    { timeout: 30_000 },
  ).toBeGreaterThanOrEqual(3);
}

async function watch(page: Page) {
  const errors: string[] = [];
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => errors.push(error.message));
  await page.addInitScript(() => {
    const w = window as TestWindow;
    const violations: string[] = [];
    w.__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as TestWindow).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(errors, where).toEqual([]);
  };
}

test.describe('phone-portrait camera screen, drawer and Home Screen manifest', () => {
  let fixture: RecorderFixture;
  let admin: Cookie;
  let id: string;
  let sample: IncidentItem;

  test.beforeAll(async () => {
    test.setTimeout(240_000);
    fixture = await RecorderFixture.start(1, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
    id = fixture.cameras[0].id;

    // Seed one real incident on the fixture's test pattern so thumbnails and Boxes are active.
    const base = (await fixture.api<Info>('GET', '/info')).value.now_us + 2 * S;
    await fixture.scriptAnalysis([
      { from_us: base, to_us: base + 3 * S, from: [0.15, 0.35, 0.14, 0.3], to: [0.7, 0.35, 0.14, 0.3] },
    ]);
    await expect.poll(async () => {
      const res = await fixture.api<IncidentPage>('GET', `/incidents?cameras=${id}&kinds=object&order=desc&limit=10`);
      const closed = res.value.items.find((i) => i.end_us != null);
      if (closed) sample = closed;
      return Boolean(closed);
    }, { timeout: 90_000, message: 'seed fixture incident' }).toBe(true);
    await fixture.scriptAnalysis([]);
  });

  test.afterAll(async () => {
    await fixture?.scriptAnalysis([]);
    await fixture?.close();
  });

  function todayIncidents(nowUs: number, count = 8): IncidentItem[] {
    const items: IncidentItem[] = [];
    for (let i = 0; i < count; i++) {
      const start = nowUs - (i + 1) * 300 * S;
      items.push({
        ...sample,
        id: randomUUID(),
        start_us: start,
        end_us: start + 25 * S,
        activity_start_us: start + 2 * S,
        activity_end_us: start + 22 * S,
      });
    }
    return items;
  }

  async function mockTodayList(page: Page, items: readonly IncidentItem[]) {
    let servedToday = false;
    await page.route('**/v0/incidents*', async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === '/v0/incidents' && url.searchParams.get('kinds') === 'camera,left_object,object,object_removed') {
        if (!servedToday) {
          servedToday = true;
          await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items, next_cursor: null }) });
          return;
        }
        await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [], next_cursor: null }) });
        return;
      }
      await route.continue();
    });
  }

  async function mockIncidentsByRange(page: Page, items: readonly IncidentItem[]) {
    await page.route('**/v0/incidents*', async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === '/v0/incidents' && url.searchParams.get('kinds') === 'camera,left_object,object,object_removed') {
        const from = Number(url.searchParams.get('from_us') ?? '0');
        const to = Number(url.searchParams.get('to_us') ?? String(Number.MAX_SAFE_INTEGER));
        const matched = items.filter((item) => item.start_us >= from && item.start_us < to);
        await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: matched, next_cursor: null }) });
        return;
      }
      await route.continue();
    });
  }

  async function openViewport(browser: Browser, width: number, height: number, hasTouch: boolean) {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch, viewport: { width, height } });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const page = await context.newPage();
    const policy = await watch(page);
    return { context, page, policy };
  }

  async function measureLayout(page: Page) {
    return page.evaluate(() => {
      const r = (sel: string) => {
        const el = document.querySelector(sel);
        if (!el) return null;
        const b = el.getBoundingClientRect();
        return { x: Math.round(b.x * 10) / 10, y: Math.round(b.y * 10) / 10, w: Math.round(b.width * 10) / 10, h: Math.round(b.height * 10) / 10 };
      };
      const scroll = document.querySelector('[data-events-scroll]');
      const scrollRect = scroll?.getBoundingClientRect() ?? null;
      const rows = [...document.querySelectorAll('[data-event-row]')];
      const rowRects = rows.map((el) => el.getBoundingClientRect());
      const sec = document.querySelector('[data-day-section]')?.getBoundingClientRect() ?? null;
      let fullRows = 0;
      if (scrollRect) {
        const topEdge = sec ? Math.max(scrollRect.top, sec.bottom) : scrollRect.top;
        for (const rr of rowRects) {
          if (rr.top >= topEdge - 0.5 && rr.bottom <= scrollRect.bottom + 0.5) fullRows++;
        }
      }
      return {
        overlay: r('[data-camera-screen] header.overlay'),
        stage: r('[data-camera-screen] .stage'),
        dock: r('[data-dock]'),
        dockNote: Boolean(document.querySelector('[data-dock-note]')),
        events: r('[data-events]'),
        drawer: document.querySelector('[data-camera-screen]')?.getAttribute('data-events-drawer') ?? 'off',
        rowH: rowRects[0] ? Math.round(rowRects[0].height * 10) / 10 : 0,
        fullRows,
      };
    });
  }

  test('Home Screen manifest and meta tags are linked, served with application/manifest+json, and all icons load', async ({ context, page }) => {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const policy = await watch(page);
    await page.goto(fixture.origin + '/settings/device');

    const meta = await page.evaluate(() => ({
      viewport: document.querySelector('meta[name="viewport"]')?.getAttribute('content') ?? '',
      appleCapable: document.querySelector('meta[name="apple-mobile-web-app-capable"]')?.getAttribute('content') ?? '',
      mobileCapable: document.querySelector('meta[name="mobile-web-app-capable"]')?.getAttribute('content') ?? '',
      statusBar: document.querySelector('meta[name="apple-mobile-web-app-status-bar-style"]')?.getAttribute('content') ?? '',
      themeColor: document.querySelector('meta[name="theme-color"]')?.getAttribute('content') ?? '',
      manifestHref: document.querySelector<HTMLLinkElement>('link[rel="manifest"]')?.getAttribute('href') ?? '',
      appleIconHref: document.querySelector<HTMLLinkElement>('link[rel="apple-touch-icon"]')?.getAttribute('href') ?? '',
    }));
    expect(meta.viewport).toContain('viewport-fit=cover');
    expect(meta.appleCapable).toBe('yes');
    expect(meta.mobileCapable).toBe('yes');
    expect(meta.statusBar).toBe('black-translucent');
    expect(meta.themeColor).toBe('#16181C');
    expect(meta.manifestHref).toMatch(/^\/assets\/manifest-[\w-]{8}\.webmanifest$/);
    expect(meta.appleIconHref).toMatch(/^\/assets\/apple-touch-icon-[\w-]{8}\.png$/);

    const res = await page.request.get(fixture.origin + meta.manifestHref);
    expect(res.status()).toBe(200);
    expect(res.headers()['content-type']).toBe('application/manifest+json');
    expect(res.headers()['content-security-policy']).toContain("manifest-src 'self'");
    const manifest = await res.json();
    expect(manifest).toMatchObject({
      name: 'Spywake',
      short_name: 'Spywake',
      display: 'standalone',
      start_url: '/',
      background_color: '#0B0C0E',
      theme_color: '#16181C',
    });
    expect(manifest.icons).toHaveLength(2);
    for (const [size, file] of [['192x192', 'brand/Web/icon-192.png'], ['512x512', 'brand/Web/icon-512.png']] as const) {
      const entry = manifest.icons.find((i: { sizes: string }) => i.sizes === size);
      expect(entry).toBeDefined();
      expect(entry.type).toBe('image/png');
      const iconRes = await page.request.get(fixture.origin + entry.src);
      expect(iconRes.status()).toBe(200);
      expect(iconRes.headers()['content-type']).toBe('image/png');
      expect(Buffer.compare(await iconRes.body(), await readFile(join(root, file)))).toBe(0);
    }
    const appleRes = await page.request.get(fixture.origin + meta.appleIconHref);
    expect(appleRes.status()).toBe(200);
    expect(appleRes.headers()['content-type']).toBe('image/png');
    expect(Buffer.compare(await appleRes.body(), await readFile(join(root, 'brand/Web/apple-touch-icon.png')))).toBe(0);

    await policy('manifest');
  });

  for (const spec of [
    { name: '440x760', width: 440, height: 760, minRows: 2 },
    { name: '390x664', width: 390, height: 664, minRows: 2 },
    { name: '440x956', width: 440, height: 956, minRows: 2 },
  ]) {
    test(`phone portrait ${spec.name}: compact overlay, shorter dock, full rows shown, non-wrapping chips, 44 px targets`, async ({ browser, browserName }) => {
      const info = (await fixture.api<Info>('GET', '/info')).value;
      const items = todayIncidents(info.now_us, 8);
      const { context, page, policy } = await openViewport(browser, spec.width, spec.height, true);
      try {
        await mockTodayList(page, items);
        await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'true');
        await expect(page.locator('[data-event-row]')).toHaveCount(items.length, { timeout: 15_000 });
        await page.waitForTimeout(200);

        const m = await measureLayout(page);

        // Overlay <= 48 px including margin; Stream and Boxes are out of the overlay.
        expect(m.overlay!.h).toBeLessThanOrEqual(48.5);
        await expect(screen(page).locator('.overlay [data-stream-chip]')).toHaveCount(0);
        await expect(screen(page).locator('.overlay [data-boxes-button]')).toHaveCount(0);

        // Drawn overlay controls are 32 px tall, 8 px from the picture's top, inside 44 px touch targets.
        const overlayControls = await page.evaluate(() => {
          const check = (sel: string) => {
            const el = document.querySelector<HTMLElement>(sel)!;
            const r = el.getBoundingClientRect();
            const before = getComputedStyle(el, '::before');
            const insetTop = parseFloat(before.top) || 0;
            const insetBottom = parseFloat(before.bottom) || 0;
            return {
              hitW: Math.round(r.width),
              hitH: Math.round(r.height),
              drawnTop: Math.round(r.top + insetTop),
              drawnH: Math.round(r.height - insetTop - insetBottom),
            };
          };
          return { back: check('.overlay .back'), timeline: check('.overlay [data-timeline-button]') };
        });
        expect(overlayControls.back).toEqual({ hitW: 44, hitH: 44, drawnTop: 8, drawnH: 32 });
        expect(overlayControls.timeline).toEqual({ hitW: 44, hitH: 44, drawnTop: 8, drawnH: 32 });

        // Dock <= 230 px tall, no zoom slider row, span button on status line between day and edge.
        expect(m.dock!.h).toBeLessThanOrEqual(230);
        await expect(page.locator('[data-dock-zoom]')).toHaveCount(0);
        const spanOrder = await page.evaluate(() => {
          const day = document.querySelector('[data-dock-day]')!.getBoundingClientRect();
          const span = document.querySelector('[data-span-button]')!.getBoundingClientRect();
          const edge = document.querySelector('[data-dock-edge]')!.getBoundingClientRect();
          return { afterDay: span.left >= day.right - 1, beforeEdge: span.right <= edge.left + 1 };
        });
        expect(spanOrder).toEqual({ afterDay: true, beforeEdge: true });

        // Events heading is gone; chips and "All events ›" sit on one non-wrapping line; day heading sticks on scroll.
        await expect(page.locator('[data-events-heading]')).toHaveCount(0);
        const chipLine = await page.evaluate(() => {
          const bar = document.querySelector('[data-class-chips]')!;
          const style = getComputedStyle(bar);
          const els = [...bar.querySelectorAll<HTMLElement>('[data-class-chip], [data-all-events]')];
          const ys = els.map((e) => Math.round(e.getBoundingClientRect().top));
          const hs = els.map((e) => Math.round(e.getBoundingClientRect().height));
          return { wrap: style.flexWrap, overflowX: style.overflowX, sameRow: ys.every((y) => Math.abs(y - ys[0]) <= 1), minH: Math.min(...hs), count: els.length };
        });
        expect(chipLine).toEqual({ wrap: 'nowrap', overflowX: 'auto', sameRow: true, minH: 44, count: 4 });

        // At least 2 full event rows fit without the drawer at 440x760, 390x664 and 440x956.
        expect(m.drawer).toBe('off');
        expect(m.fullRows).toBeGreaterThanOrEqual(spec.minRows);

        // Sticky day heading stays at the top of the list as it scrolls.
        const sticky = await page.evaluate(() => {
          const scroll = document.querySelector<HTMLElement>('[data-events-scroll]')!;
          const sec = document.querySelector<HTMLElement>('[data-day-section]')!;
          const before = sec.getBoundingClientRect().top;
          scroll.scrollTop = 100;
          const after = sec.getBoundingClientRect().top;
          scroll.scrollTop = 0;
          return { before: Math.round(before), after: Math.round(after), scrollTop: Math.round(scroll.scrollHeight - scroll.clientHeight) };
        });
        if (sticky.scrollTop > 20) expect(Math.abs(sticky.after - sticky.before)).toBeLessThanOrEqual(1);

        // Every visible control in overlay, dock and chips keeps >= 44 px touch target and stays on screen.
        const targets = await page.evaluate(() => {
          const els = [...document.querySelectorAll<HTMLElement>(
            '[data-camera-screen] .overlay a, [data-camera-screen] .overlay button, [data-camera-dock] button, [data-class-chips] button, [data-class-chips] a',
          )];
          return els.map((e) => {
            const r = e.getBoundingClientRect();
            return { name: e.getAttribute('aria-label') || e.textContent?.trim() || e.className, w: r.width, h: r.height, x: r.x, right: r.right };
          }).filter((t) => t.w > 0 && t.h > 0);
        });
        expect(targets.length).toBeGreaterThan(10);
        for (const t of targets) {
          expect({ name: t.name, ok: t.w >= 43.5 && t.h >= 43.5 }, `${spec.name} ${t.name}`).toEqual({ name: t.name, ok: true });
          expect(t.x, `${spec.name} ${t.name} left`).toBeGreaterThanOrEqual(-0.5);
          expect(t.right, `${spec.name} ${t.name} right`).toBeLessThanOrEqual(spec.width + 0.5);
        }

        if (process.env.SW_CAMERA_PHONE_SHOTS === '1' && browserName === 'chromium' && (spec.name === '440x760' || spec.name === '390x664')) {
          const dir = join(root, 'web/test-results/shots/p29');
          await mkdir(dir, { recursive: true });
          await page.screenshot({ path: join(dir, `${spec.name}-panel.png`) });
        }

        await policy(`phone portrait ${spec.name}`);
      } finally {
        await context.close();
      }
    });
  }

  test('phone portrait controls: ⋯ reaches Stream (4K) and Boxes, span menu sets span, All events › opens filtered browser', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 6);
    const { context, page, policy } = await openViewport(browser, 440, 760, true);
    try {
      await mockTodayList(page, items);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await expect(page.locator('[data-event-row]')).toHaveCount(items.length, { timeout: 15_000 });

      // 1. Span menu sets the span and ticks the current one.
      await expect(page.locator('[data-span-button]')).toHaveText('1 h');
      await page.locator('[data-span-button]').tap();
      const spanMenu = page.locator('[data-dock-menu="span"]');
      await expect(spanMenu).toBeVisible();
      const spanLabels = await spanMenu.locator('[data-span-option]').evaluateAll((els) => els.map((e) => e.querySelector('span')?.textContent));
      expect(spanLabels).toEqual(['5 min', '15 min', '1 h', '4 h', '12 h', '24 h']);
      await expect(spanMenu.locator(`[data-span-option="${HOUR}"]`)).toHaveAttribute('aria-checked', 'true');
      await spanMenu.locator(`[data-span-option="${4 * HOUR}"]`).tap();
      await expect(spanMenu).toHaveCount(0);
      await expect(page.locator('[data-span-button]')).toHaveText('4 h');
      expect((await page.evaluate(() => (window as TestWindow).swCameraTimeline?.().view.spanUs))).toBe(4 * HOUR);
      // Reopen to confirm 4 h is now ticked.
      await page.locator('[data-span-button]').tap();
      await expect(page.locator(`[data-span-option="${4 * HOUR}"]`)).toHaveAttribute('aria-checked', 'true');
      await page.keyboard.press('Escape');
      await expect(spanMenu).toHaveCount(0);

      // 2. ⋯ menu has Stream and Boxes as its first items and both work.
      await page.locator('[data-more]').tap();
      const moreMenu = page.locator('[data-dock-menu="more"]');
      await expect(moreMenu).toBeVisible();
      const firstTwo = await moreMenu.locator('button[role="menuitem"]').evaluateAll((els) => els.slice(0, 2).map((e) => e.textContent?.trim() ?? ''));
      expect(firstTwo[0]).toMatch(/^Stream · (4K|HD|SD)$/);
      expect(firstTwo[1]).toMatch(/^Boxes/);

      // Stream opens the stream choice dialog and switches to Sub, then back to Main.
      await moreMenu.locator('[data-more-stream]').tap();
      await expect(page.locator('[data-stream-menu]')).toBeVisible();
      await page.locator('[data-stream-choice="sub"]').tap();
      await expect(page.locator('[data-stream-menu]')).toHaveCount(0);
      await page.locator('[data-more]').tap();
      await expect(page.locator('[data-more-stream]')).toContainText('Stream · ');
      await page.locator('[data-more-stream]').tap();
      // Kept on sub -> opens the StreamChip note dialog with Try main/4K/HD again.
      await expect(page.locator('[data-stream-note="kept"]')).toBeVisible();
      await page.locator('[data-stream-note-action="try-main"]').tap();
      await expect(page.locator('[data-stream-note]')).toHaveCount(0);

      // Boxes opens the Boxes settings dialog and toggles Show boxes.
      await page.locator('[data-more]').tap();
      await page.locator('[data-more-boxes]').tap();
      const boxesMenu = page.locator('[data-boxes-menu]');
      await expect(boxesMenu).toBeVisible();
      const boxesSwitch = boxesMenu.locator('[data-boxes-setting="boxes"]');
      await expect(boxesSwitch).toBeChecked();
      await boxesSwitch.click();
      await expect(boxesSwitch).not.toBeChecked();
      await page.keyboard.press('Escape');
      await expect(boxesMenu).toHaveCount(0);
      await page.locator('[data-more]').tap();
      await expect(page.locator('[data-more-boxes]')).toContainText('Off');
      await page.keyboard.press('Escape');

      // 3. "All events ›" navigates to /events filtered to this camera.
      await page.locator('[data-all-events]').tap();
      await expect(page).toHaveURL(`${fixture.origin}/events?cams=${id}`);

      await policy('phone portrait controls');
    } finally {
      await context.close();
    }
  });

  test('phone portrait has Camera settings in the timeline’s More menu', async ({ browser }) => {
    const { context, page } = await openViewport(browser, 440, 760, true);
    try {
      const address = `${fixture.origin}/camera/${id}?panel=1`;
      await page.goto(address);
      await drawing(page);
      await expect(screen(page).locator('.overlay').getByRole('link', { name: 'Camera settings' })).toHaveCount(0);
      await page.getByRole('button', { name: 'More', exact: true }).tap();
      const next = page.getByRole('menuitem', { name: 'Copy camera settings link' });
      await next.focus();
      await page.keyboard.press('ArrowUp');
      const settings = page.getByRole('menuitem', { name: 'Camera settings', exact: true });
      await expect(settings).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(page).toHaveURL(`${fixture.origin}/settings/cameras/${id}`);
      await page.goBack();
      await expect(page).toHaveURL(address);
      await expect(screen(page)).toHaveAttribute('data-camera', id);
    } finally {
      await context.close();
    }
  });

  test('events drawer applies when space under the dock holds fewer than two full rows, opens to 64%, keeps class filter, closes by drag/scrim/Esc, and switches live on resize', async ({ browser, browserName }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 8);
    const { context, page, policy } = await openViewport(browser, 390, 560, true);
    try {
      await mockTodayList(page, items);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);

      // Fewer than 2 full rows fit at 390x560 -> drawer applies, handle sits under dock, picture centres above dock.
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      const handle = page.locator('[data-events-drawer-handle]');
      await expect(handle).toBeVisible();
      await expect(handle).toHaveText(`Events · ${items.length} today`, { timeout: 15_000 });
      const closedGeom = await page.evaluate(() => {
        const stage = document.querySelector('[data-camera-screen] .stage')!.getBoundingClientRect();
        const canvas = document.querySelector('[data-live-canvas]')!.getBoundingClientRect();
        const dock = document.querySelector('[data-dock]')!.getBoundingClientRect();
        const h = document.querySelector('[data-events-drawer-handle]')!.getBoundingClientRect();
        return {
          dockBelowStage: Math.abs(dock.top - stage.bottom) <= 1,
          handleBelowDock: Math.abs(h.top - dock.bottom) <= 2,
          handleBottom: Math.round(h.bottom),
          handleH: Math.round(h.height),
          centeredY: Math.abs((canvas.top - stage.top) - (stage.bottom - canvas.bottom)) <= 2,
        };
      });
      expect(closedGeom).toEqual({ dockBelowStage: true, handleBelowDock: true, handleBottom: 560, handleH: 52, centeredY: true });

      if (process.env.SW_CAMERA_PHONE_SHOTS === '1' && browserName === 'chromium') {
        const dir = join(root, 'web/test-results/shots/p29');
        await mkdir(dir, { recursive: true });
        await page.screenshot({ path: join(dir, '390x560-drawer-closed.png') });
      }

      // Open drawer -> 64% of screen height over picture.
      await handle.tap();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      const panel = page.locator('[data-events-drawer-panel]');
      await expect(panel).toBeVisible();
      await page.waitForTimeout(300);
      const panelBox = (await panel.boundingBox())!;
      expect(panelBox.height).toBeCloseTo(560 * 0.64, 0);

      if (process.env.SW_CAMERA_PHONE_SHOTS === '1' && browserName === 'chromium') {
        const dir = join(root, 'web/test-results/shots/p29');
        await mkdir(dir, { recursive: true });
        await page.screenshot({ path: join(dir, '390x560-drawer-open.png') });
      }

      // Toggle People chip -> kept after close & reopen.
      await panel.locator('[data-class-chip="person"]').tap();
      await expect(panel.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');

      // 1. Close by Esc (panel stays up!).
      await page.keyboard.press('Escape');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');

      // Reopen -> People chip choice kept.
      await handle.tap();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(panel.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');

      // 2. Close by tapping the dimmed picture scrim (panel stays up!).
      await page.touchscreen.tap(195, 60);
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');

      // 3. Reopen and close by dragging the handle down.
      await handle.tap();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await page.waitForTimeout(300);
      const closeHandle = (await page.locator('[data-events-drawer-close-handle]').boundingBox())!;
      const hx = closeHandle.x + closeHandle.width / 2;
      const hy = closeHandle.y + closeHandle.height / 2;
      await page.mouse.move(hx, hy);
      await page.mouse.down();
      await page.mouse.move(hx, hy + 80, { steps: 6 });
      await page.mouse.up();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');

      // 4. Resize taller (Safari bars collapsing / rotating to 440x760) -> switches immediately to inline list, keeping class filter!
      await page.setViewportSize({ width: 440, height: 760 });
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');
      await expect(page.locator('[data-events-drawer-handle]')).toHaveCount(0);
      await expect(page.locator('[data-class-chip="person"]')).toHaveAttribute('aria-pressed', 'true');

      // Resize shorter again -> switches immediately back to drawer.
      await page.setViewportSize({ width: 390, height: 560 });
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await expect(page.locator('[data-events-drawer-handle]')).toBeVisible();

      await policy('events drawer');
    } finally {
      await context.close();
    }
  });

  /** The dock with the longest words it can have, at `time`: with the span in the timeline's label, or the way back from a visit. */
  const longestWords = (page: Page, time: string, visiting: boolean) => page.locator('[data-camera-dock]').evaluate((dock, { time, visiting }) => {
    const go = dock.querySelector('[data-go-live]')!;
    // New nodes: the page goes on writing the time it plays into its own.
    dock.querySelector('[data-dock-time]')!.replaceChildren(time);
    dock.querySelector('[data-dock-day]')!.innerHTML = '<span><span data-drop="weekday">Wed </span>30 Dec</span>';
    const span = dock.querySelector('[data-span-button]')!;
    span.innerHTML = '<span>12 h 30<span data-drop="minutes"> min</span></span>';
    dock.querySelector('[data-dock-zoom]')?.classList.toggle('visiting', visiting);
    if (visiting) {
      const arrow = dock.querySelector('[data-more] svg')!.cloneNode(true) as Element;
      arrow.classList.add('sm');
      span.prepend(arrow);
    }
    if (go.querySelector('.badge')) return;
    const badge = document.createElement('span');
    badge.className = ['badge', ...go.classList].filter((name) => name === 'badge' || name.startsWith('svelte')).join(' ');
    badge.textContent = '12';
    go.append(badge);
  }, { time, visiting });
  /** What runs off the dock or lies over something else in it, once a window `width` wide is drawn. */
  const misplaced = (page: Page, width: number) => page.locator('[data-camera-dock]').evaluate(async (dock, width) => {
    while (innerWidth !== width) await new Promise(requestAnimationFrame);
    await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
    const edge = dock.getBoundingClientRect();
    const all = [...dock.querySelectorAll('button, input, [data-dock-time], .track')]
      .map((item) => ({ name: item.getAttribute('aria-label') ?? item.textContent!.trim().slice(0, 14), box: item.getBoundingClientRect() })).filter(({ box }) => box.width > 0);
    const over = (a: DOMRect, b: DOMRect) => Math.min(a.right, b.right) - Math.max(a.left, b.left) > 0.5 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 0.5;
    return [
      ...all.filter(({ box }) => box.left < edge.left || box.right > edge.right).map(({ name }) => `${name} runs off`),
      ...all.flatMap((a, i) => all.slice(i + 1).filter((b) => over(a.box, b.box)).map((b) => `${a.name} over ${b.name}`)),
    ];
  }, width);

  test('the dock’s controls fit a phone held upright at every width from 320 to 600, with their longest words in 24-hour and 12-hour time', async ({ browser }) => {
    test.setTimeout(240_000);
    const { now_us: now } = (await fixture.api<Info>('GET', '/info')).value;
    const { context, page, policy } = await openViewport(browser, 320, 1000, true);
    try {
      await page.goto(`${fixture.origin}/camera/${id}?panel=1&t=${now - 5 * S}`);
      await expect(page.locator('[data-go-live]')).toBeVisible({ timeout: 30_000 });
      await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'narrow');
      // Play and pause are drawn 11.5 px high, as on the Mac.
      const glyph = await page.locator('[data-play] svg > *').first().evaluate((path) => path.getBoundingClientRect().height);
      expect(glyph).toBeGreaterThan(11);
      expect(glyph).toBeLessThan(12.1);
      const bad: string[] = [];
      for (const [time, visiting] of [['20:58:48', false], ['10:58:48\u00a0PM', false], ['20:58:48', true], ['10:58:48\u00a0PM', true]] as const) {
        await page.setViewportSize({ width: 598, height: 1000 });
        // Drawn at that width first: back at the last drawn one within a frame, the page would hear of no change of size.
        await misplaced(page, 598);
        await longestWords(page, time, visiting);
        for (let width = 320; width < 600; width += 2) {
          await page.setViewportSize({ width, height: 1000 });
          const found = await misplaced(page, width);
          if (found.length) bad.push(`${width}, ${time}${visiting ? ', visiting' : ''}: ${found.join(', ')}`);
        }
      }
      expect(bad).toEqual([]);
      await policy('the dock at every width');
    } finally {
      await context.close();
    }
  });

  test('the dock’s controls fit a window from 760 to 920 wide, with a mouse and with fingers, with their longest words in 24-hour and 12-hour time', async ({ browser }) => {
    test.setTimeout(150_000);
    const { now_us: now } = (await fixture.api<Info>('GET', '/info')).value;
    const bad: string[] = [];
    for (const touch of [false, true]) {
      const { context, page, policy } = await openViewport(browser, 760, 900, touch);
      try {
        await page.goto(`${fixture.origin}/camera/${id}?panel=1&t=${now - 5 * S}`);
        await expect(page.locator('[data-go-live]')).toBeVisible({ timeout: 30_000 });
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'wide');
        for (const [time, visiting] of [['20:58:48', false], ['10:58:48\u00a0PM', false], ['20:58:48', true], ['10:58:48\u00a0PM', true]] as const) {
          await longestWords(page, time, visiting);
          await page.locator('[data-speed]').evaluate((speed) => { speed.textContent = '16×'; });
          for (let width = 760; width <= 920; width += 8) {
            await page.setViewportSize({ width, height: 900 });
            const found = await misplaced(page, width);
            if (found.length) bad.push(`${width}, ${touch ? 'touch' : 'mouse'}, ${time}${visiting ? ', visiting' : ''}: ${found.join(', ')}`);
          }
        }
        await policy('the wide dock');
      } finally {
        await context.close();
      }
    }
    expect(bad).toEqual([]);
  });

  test('a clock that ticks doesn’t fit the dock’s first row again', async ({ browser }) => {
    const { context, page } = await openViewport(browser, 320, 640, true);
    try {
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      const time = page.locator('[data-dock-time]');
      await expect(page.locator('[data-edge-chip]')).toHaveText('Live', { timeout: 30_000 });
      await expect(page.locator('.first')).toHaveAttribute('data-fit', /day-steps/);
      // Fitting from the start tries the row with nothing given up first.
      await page.locator('.first').evaluate((row) => {
        const was: string[] = [];
        (window as unknown as { was: string[] }).was = was;
        new MutationObserver((records) => was.push(...records.map((record) => record.oldValue!))).observe(row, { attributeFilter: ['data-fit'], attributeOldValue: true });
      });
      for (let ticks = 0; ticks < 3; ticks++) {
        const shown = await time.textContent();
        await expect(time).not.toHaveText(shown!);
      }
      expect((await page.evaluate(() => (window as unknown as { was: string[] }).was)).filter((steps) => steps === '')).toEqual([]);
    } finally {
      await context.close();
    }
  });

  test('the dock’s controls fit a phone held sideways, with their longest words in 24-hour and 12-hour time', async ({ browser }) => {
    const { now_us: now } = (await fixture.api<Info>('GET', '/info')).value;
    for (const [width, height] of [[568, 320], [640, 360], [667, 375], [780, 360], [844, 390]]) {
      const { context, page, policy } = await openViewport(browser, width, height, true);
      try {
        await page.goto(`${fixture.origin}/camera/${id}?panel=1&t=${now - 5 * S}`);
        await expect(page.locator('[data-go-live]')).toBeVisible({ timeout: 30_000 });
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'overlay');
        for (const [time, visiting] of [['20:58:48', false], ['10:58:48\u00a0PM', false], ['20:58:48', true], ['10:58:48\u00a0PM', true]] as const) {
          await longestWords(page, time, visiting);
          expect(await misplaced(page, width), `${width}×${height}, ${time}${visiting ? ', visiting' : ''}`).toEqual([]);
        }
        await policy(`the dock at ${width}×${height}`);
      } finally {
        await context.close();
      }
    }
  });

  test('desktop (1440×900) and phone landscape (844×390) measure exactly as designed', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 8);

    // Desktop 1440×900: overlay h=120 under the bar, stage w=1080 h=752.2, dock h=147.8 (with note), events x=1080 w=360 h=900.
    {
      const { context, page, policy } = await openViewport(browser, 1440, 900, false);
      try {
        await mockTodayList(page, items);
        await page.goto(`${fixture.origin}/camera/${id}?panel=1&events=1`);
        await drawing(page);
        await expect(page.locator('[data-event-row]')).toHaveCount(items.length, { timeout: 15_000 });
        await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'false');
        await expect(screen(page)).toHaveAttribute('data-layout', 'side');
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'wide');
        const m = await measureLayout(page);

        const screenshot = process.env.SW_CAM_SETTINGS_SHOT;
        if (screenshot && browser.browserType().name() === 'chromium') {
          const header = screen(page).locator('[data-camera-bar]');
          await page.keyboard.press('Shift');
          await header.getByRole('link', { name: 'Camera settings' }).hover();
          await expect(header.getByRole('link', { name: 'Camera settings' })).toBeVisible();
          await header.screenshot({ path: screenshot, animations: 'disabled', style: 'canvas { visibility: hidden !important; }' });
        }

        // Under the bar (44) the row of the camera's name (44, 4 below it), and 28 of the gradient.
        expect(m.overlay).toEqual({ x: 0, y: 0, w: 1080, h: 120 });
        expect(m.events).toEqual({ x: 1080, y: 0, w: 360, h: 900 });
        expect(m.stage!.w).toBe(1080);
        expect(Math.abs(m.dock!.h - (m.dockNote ? 147.8 : 125))).toBeLessThanOrEqual(2);
        expect(m.stage!.h + m.dock!.h).toBeCloseTo(900, 0);
        await expect(screen(page).locator('.overlay [data-stream-chip]')).toBeVisible();
        await expect(screen(page).locator('[data-camera-bar] [data-boxes-button]')).toBeVisible();
        await expect(page.locator('[data-dock-zoom]')).toBeVisible();
        await expect(page.locator('[data-events-heading]')).toBeVisible();
        await policy('desktop 1440x900 baseline');
      } finally {
        await context.close();
      }
    }

    // Phone landscape 844×390: main baseline was overlay h=82, stage 844×390, dock x=12 w=820 h=176.8 (with note), events 0×0.
    {
      const { context, page, policy } = await openViewport(browser, 844, 390, true);
      try {
        await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'false');
        await expect(screen(page)).toHaveAttribute('data-layout', 'floating');
        await expect(screen(page)).toHaveAttribute('data-dock-arrangement', 'overlay');
        const m = await measureLayout(page);
        expect(m.overlay).toEqual({ x: 0, y: 0, w: 844, h: 82 });
        expect(m.stage).toEqual({ x: 0, y: 0, w: 844, h: 390 });
        expect(m.dock!.x).toBe(12);
        expect(m.dock!.w).toBe(820);
        expect(Math.abs(m.dock!.h - (m.dockNote ? 176.8 : 156))).toBeLessThanOrEqual(2);
        expect(m.events!.w * m.events!.h).toBe(0);
        await expect(screen(page).locator('.overlay [data-stream-chip]')).toBeVisible();
        await expect(screen(page).locator('.overlay [data-boxes-button]')).toBeVisible();
        await expect(page.locator('[data-dock-zoom]')).toBeVisible();
        await policy('phone landscape 844x390 baseline');
      } finally {
        await context.close();
      }
    }
  });

  test('resizing between 390×760 and 600×760 closes open span and ⋯ menus, restores visible focus, and keeps Tab and camera keys working', async ({ browser }) => {
    const { context, page, policy } = await openViewport(browser, 390, 760, true);
    try {
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'true');

      const firstDockControl = page.locator('[data-camera-dock]').locator('button:enabled:visible, input:enabled:visible').first();
      const checkKeysWork = async (label: string) => {
        const before = await page.evaluate(() => document.activeElement?.outerHTML ?? '');
        await page.keyboard.press('Tab');
        const after = await page.evaluate(() => document.activeElement?.outerHTML ?? '');
        expect(after, `Tab moved focus after ${label}`).not.toBe(before);
        await page.keyboard.press('t');
        await expect(screen(page), `T closes panel after ${label}`).toHaveAttribute('data-panel', 'down');
        await page.keyboard.press('t');
        await expect(screen(page), `T reopens panel after ${label}`).toHaveAttribute('data-panel', 'up');
      };

      // 1. Open Span menu at 390×760, resize to 600×760: menu closes, focus lands on a shown dock control.
      await page.locator('[data-span-button]').click();
      await expect(page.locator('[data-dock-menu="span"]')).toBeVisible();
      await page.setViewportSize({ width: 600, height: 760 });
      await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'false');
      await expect(page.locator('[data-dock-menu="span"]')).toHaveCount(0);
      await expect(firstDockControl).toBeFocused();
      await checkKeysWork('span 390->600');

      // 2. Open ⋯ menu at 390×760 (in actions), resize to 600×760 (⋯ moves to zoom): menu closes, focus on shown control.
      await page.setViewportSize({ width: 390, height: 760 });
      await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'true');
      await page.locator('[data-more]').click();
      await expect(page.locator('[data-dock-menu="more"]')).toBeVisible();
      await page.setViewportSize({ width: 600, height: 760 });
      await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'false');
      await expect(page.locator('[data-dock-menu="more"]')).toHaveCount(0);
      await expect(firstDockControl).toBeFocused();
      await checkKeysWork('more 390->600');

      // 3. Open ⋯ menu at 600×760 (in zoom), resize back to 390×760 (⋯ moves to actions): menu closes, focus on shown control.
      await page.locator('[data-more]').click();
      await expect(page.locator('[data-dock-menu="more"]')).toBeVisible();
      await page.setViewportSize({ width: 390, height: 760 });
      await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'true');
      await expect(page.locator('[data-dock-menu="more"]')).toHaveCount(0);
      await expect(firstDockControl).toBeFocused();
      await checkKeysWork('more 600->390');

      await policy('menu resize');
    } finally {
      await context.close();
    }
  });

  test('events drawer focuses handle on open, keeps background inert, traps Tab/Shift+Tab, restores focus on pick/Esc/resize, and two Esc presses close drawer then panel', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 2);
    const { context, page, policy } = await openViewport(browser, 390, 560, true);
    try {
      await mockTodayList(page, items);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');

      const handle = page.locator('[data-events-drawer-handle]');
      await handle.focus();
      await expect(handle).toBeFocused();
      await page.keyboard.press('Enter');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');

      // Focus moves to the drawer's close handle and background regions are inert.
      const closeHandle = page.locator('[data-events-drawer-close-handle]');
      await expect(closeHandle).toBeFocused();
      const drawer = page.locator('[data-events-drawer-panel]');
      const rows = drawer.locator('[data-event-row]');
      await expect(rows).toHaveCount(items.length, { timeout: 10_000 });
      // Let pagination settle so the last Tab stop stays in place during the wrap check.
      await expect(drawer.locator('[data-events-end]')).toBeVisible({ timeout: 10_000 });
      const inertState = await page.evaluate(() => ({
        stageInert: (document.querySelector('[data-camera-screen] .stage') as HTMLElement | null)?.inert ?? false,
        dockInert: (document.querySelector('[data-dock]') as HTMLElement | null)?.inert ?? false,
        eventsInert: (document.querySelector('[data-events]') as HTMLElement | null)?.inert ?? false,
      }));
      expect(inertState).toEqual({ stageInert: true, dockInert: true, eventsInert: true });

      // Shift+Tab wraps to the last focusable item inside the drawer, never reaching the dock behind it; Tab returns to close handle.
      const inDrawer = () => page.evaluate(() => {
        const panel = document.querySelector('[data-events-drawer-panel]');
        return !!panel && panel.contains(document.activeElement);
      });
      await page.keyboard.press('Shift+Tab');
      await expect(rows.last()).toBeFocused();
      await page.keyboard.press('Tab');
      await expect(closeHandle).toBeFocused();
      for (let i = 0; i < 6; i++) {
        await page.keyboard.press('Tab');
        expect(await inDrawer(), `Tab step ${i + 1} stays inside drawer`).toBe(true);
      }

      // A focused control can disappear when the list loads more events. Tab must still go back into the drawer.
      await page.evaluate(() => (document.activeElement as HTMLElement).blur());
      await page.keyboard.press('Shift+Tab');
      await expect(rows.last()).toBeFocused();

      // Picking a row with Enter closes the drawer and restores focus to the drawer handle.
      const firstRow = rows.first();
      await firstRow.focus();
      await page.keyboard.press('Enter');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await expect(handle).toBeFocused();

      // Reopen drawer and resize taller while open: drawer closes and focus lands on a shown dock control.
      await page.keyboard.press('Enter');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(closeHandle).toBeFocused();
      await page.setViewportSize({ width: 440, height: 760 });
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');
      await expect.poll(() => page.evaluate(() => {
        const el = document.activeElement as HTMLElement | null;
        const dock = document.querySelector('[data-camera-dock]');
        if (!el || !dock || !dock.contains(el)) return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 && getComputedStyle(el).display !== 'none';
      })).toBe(true);

      // Reopen drawer and rotate to phone landscape (844×390): panel stays up, drawer closes, and focus lands on a dock control.
      // Drive the container to 844×390 first so ResizeObserver flips eventsMounted false ahead of window.resize (as Safari rotation can).
      await page.setViewportSize({ width: 390, height: 560 });
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await handle.click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(closeHandle).toBeFocused();
      await page.evaluate(() => {
        const main = document.querySelector<HTMLElement>('main[data-screen]')!;
        main.style.flex = 'none';
        main.style.width = '844px';
        main.style.height = '390px';
      });
      await expect(screen(page)).toHaveAttribute('data-layout', 'floating');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');
      await expect.poll(() => page.evaluate(() => {
        const el = document.activeElement as HTMLElement | null;
        const dock = document.querySelector('[data-camera-dock]');
        if (!el || !dock || !dock.contains(el)) return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 && getComputedStyle(el).display !== 'none';
      })).toBe(true);
      await page.setViewportSize({ width: 844, height: 390 });
      await page.evaluate(() => {
        const main = document.querySelector<HTMLElement>('main[data-screen]')!;
        main.style.flex = '';
        main.style.width = '';
        main.style.height = '';
      });
      await expect(screen(page)).toHaveAttribute('data-layout', 'floating');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');

      // Resize back to 390×560, open drawer, press Esc twice: first closes drawer (focus to handle), second closes panel.
      await page.setViewportSize({ width: 390, height: 560 });
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await handle.click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(closeHandle).toBeFocused();
      await page.keyboard.press('Escape');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(handle).toBeFocused();
      await page.keyboard.press('Escape');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');

      await policy('drawer focus');
    } finally {
      await context.close();
    }
  });

  test('a closed drawer does not auto-page history or scroll selections until opened', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const nowUs = info.now_us;

    // 1. Hold the first history reply until the closed drawer mounts, then answer with two recent rows and empty older days.
    {
      const items = todayIncidents(nowUs, 2);
      const { context, page, policy } = await openViewport(browser, 390, 560, true);
      try {
        let releaseFirst!: () => void;
        const firstGate = new Promise<void>((resolve) => { releaseFirst = resolve; });
        let firstHeld = false;
        const historyRequests: string[] = [];

        await page.route('**/v0/incidents*', async (route) => {
          const url = new URL(route.request().url());
          if (url.pathname === '/v0/incidents' && url.searchParams.get('kinds') === 'camera,left_object,object,object_removed') {
            historyRequests.push(route.request().url());
            if (!firstHeld) {
              firstHeld = true;
              await firstGate;
            }
            const from = Number(url.searchParams.get('from_us') ?? '0');
            const to = Number(url.searchParams.get('to_us') ?? String(Number.MAX_SAFE_INTEGER));
            const matched = items.filter((item) => item.start_us >= from && item.start_us < to);
            await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: matched, next_cursor: null }) });
            return;
          }
          await route.continue();
        });

        await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
        await expect.poll(() => historyRequests.length).toBeGreaterThanOrEqual(1);
        const initialCount = historyRequests.length;
        releaseFirst();

        const drawer = page.locator('[data-events-drawer-panel]');
        await expect(drawer.locator('[data-event-row]')).toHaveCount(items.length, { timeout: 10_000 });
        await page.waitForTimeout(600);
        expect(historyRequests.length, 'closed drawer must not page older days').toBe(initialCount);
        await expect(drawer.locator('[data-events-end]')).toHaveCount(0);

        // Opening the drawer runs the paging check and loads older days to the 30-day end.
        await page.locator('[data-events-drawer-handle]').click();
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
        await expect(drawer.locator('[data-events-end]')).toBeVisible({ timeout: 10_000 });
        expect(historyRequests.length).toBeGreaterThan(initialCount);
        await policy('closed drawer paging');
      } finally {
        await context.close();
      }
    }

    // 2. A selection made while the drawer is closed does not scroll the hidden list until the drawer opens;
    // closing clears the model's scrolled-down state for live arrivals and reopening scrolls the selection back into view.
    {
      const items = todayIncidents(nowUs, 20);
      const oldest = items[items.length - 1];
      const { context, page, policy } = await openViewport(browser, 390, 560, true);
      try {
        type MirrorEntry = { id: string; version: number; resource: { kind: string; data: Record<string, unknown> } };
        let cursor: { generation: string; revision: number } | null = null;
        let toPage: ((message: string) => void) | null = null;
        await page.route('**/v0/snapshot*', async (route) => {
          const response = await route.fetch();
          const body = await response.json() as { generation: string; revision: number; items: MirrorEntry[] };
          cursor = { generation: body.generation, revision: body.revision };
          await route.fulfill({ response, json: body });
        });
        await page.routeWebSocket(/\/v0\/events/, (ws) => {
          const server = ws.connectToServer();
          server.onMessage((message) => {
            if (typeof message === 'string') {
              const event = JSON.parse(message) as { type: string; generation: string; revision: number };
              if (event.type === 'transaction' && (!cursor || event.revision > cursor.revision)) {
                cursor = { generation: event.generation, revision: event.revision };
              }
            }
            ws.send(message);
          });
          toPage = (message) => ws.send(message);
        });
        const sendLiveIncident = (offsetUs: number) => {
          if (!cursor || !toPage) throw new Error('The mirror has not started.');
          const prev = cursor;
          const next = { generation: prev.generation, revision: prev.revision + 1 };
          cursor = next;
          const ts = nowUs + offsetUs;
          const entry: MirrorEntry = {
            id: randomUUID(),
            version: 1,
            resource: {
              kind: 'incident',
              data: {
                camera_id: id,
                kind: 'object',
                classes: [1],
                zone_ids: [],
                track_ids: [randomUUID()],
                start_us: ts,
                end_us: null,
                activity_start_us: ts,
                activity_end_us: ts,
              },
            },
          };
          toPage(JSON.stringify({ type: 'transaction', generation: next.generation, previous: prev.revision, revision: next.revision, changes: [{ op: 'upsert', entry }] }));
        };

        await mockIncidentsByRange(page, items);
        await page.route(`**/v0/incidents/${oldest.id}`, async (route) => {
          await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(oldest) });
        });
        await page.goto(`${fixture.origin}/camera/${id}?panel=1&ev=${oldest.id}`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
        await expect(screen(page)).toHaveAttribute('data-selected-event', oldest.id, { timeout: 10_000 });
        const drawer = page.locator('[data-events-drawer-panel]');
        await expect(drawer.locator('[data-event-row]')).toHaveCount(items.length, { timeout: 10_000 });
        await page.waitForTimeout(200);

        const scrollBefore = await drawer.evaluate((panel) => {
          const scroll = panel.querySelector<HTMLElement>('[data-events-scroll]')!;
          return scroll.scrollTop;
        });
        expect(scrollBefore, 'closed drawer must not scroll selected row').toBe(0);

        const rowInView = () => drawer.evaluate((panel, selectedId) => {
          const scroll = panel.querySelector<HTMLElement>('[data-events-scroll]')!;
          const row = panel.querySelector<HTMLElement>(`[data-event-row="${selectedId}"]`);
          if (!row) return false;
          const sr = scroll.getBoundingClientRect();
          const rr = row.getBoundingClientRect();
          return scroll.scrollTop > 0 && rr.top >= sr.top - 1 && rr.bottom <= sr.bottom + 1;
        }, oldest.id);

        await page.locator('[data-events-drawer-handle]').click();
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
        await expect.poll(rowInView, { timeout: 10_000 }).toBe(true);

        // Scroll away from the selected row (> 20 px threshold so scrolledDown turns true), confirm a live arrival is held.
        const scrolledTo = await drawer.evaluate((panel) => {
          const scroll = panel.querySelector<HTMLElement>('[data-events-scroll]')!;
          scroll.scrollTop = 60;
          scroll.dispatchEvent(new Event('scroll'));
          return scroll.scrollTop;
        });
        expect(scrolledTo).toBeGreaterThan(20);
        expect(await rowInView()).toBe(false);
        await expect.poll(() => toPage !== null && cursor !== null).toBe(true);
        sendLiveIncident(0);
        await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraTimeline?.().events)).toMatchObject({
          listRows: items.length,
          newEventCount: 1,
        });

        // Closing the drawer runs the scroll-state cleanup (scrolledDown = false), revealing the held arrival and keeping live arrivals unheld.
        await page.keyboard.press('Escape');
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
        await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraTimeline?.().events)).toMatchObject({
          listRows: items.length + 1,
          newEventCount: 0,
        });
        sendLiveIncident(120 * S);
        await expect.poll(() => page.evaluate(() => (window as TestWindow).swCameraTimeline?.().events)).toMatchObject({
          listRows: items.length + 2,
          newEventCount: 0,
        });
        await expect(drawer.locator('[data-new-events-pill]')).toHaveCount(0);

        // Reopening the drawer scrolls the selected row back into view.
        await page.locator('[data-events-drawer-handle]').click();
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
        await expect.poll(rowInView, { timeout: 5_000 }).toBe(true);
        await policy('selection scroll on open');
      } finally {
        await context.close();
      }
    }
  });

  test('measured two-row threshold handles a day boundary and wrapped class tags with ±8 px hysteresis', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const nowUs = info.now_us;

    // 1. Day boundary between the first two rows: one Today, one Yesterday (an hour before midnight).
    // At 390×632 (~205 px under dock) the two rows and both day headings need ~216 px, so the list goes to the drawer.
    {
      // Hours before now would be two days back in the small hours, which the list has not loaded yet.
      const yesterdayUs = new Date(nowUs / 1_000).setHours(0, 0, 0, 0) * 1_000 - 3600 * S;
      const dayItems: IncidentItem[] = [
        {
          ...sample,
          id: randomUUID(),
          start_us: nowUs - 5 * 60 * S,
          end_us: nowUs - 5 * 60 * S + 8 * S,
          activity_start_us: nowUs - 5 * 60 * S,
          activity_end_us: nowUs - 5 * 60 * S + 8 * S,
          classes: [1],
        },
        {
          ...sample,
          id: randomUUID(),
          start_us: yesterdayUs,
          end_us: yesterdayUs + 8 * S,
          activity_start_us: yesterdayUs,
          activity_end_us: yesterdayUs + 8 * S,
          classes: [2],
        },
      ];
      const { context, page, policy } = await openViewport(browser, 390, 632, true);
      try {
        await mockIncidentsByRange(page, dayItems);
        await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed', { timeout: 10_000 });
        // Growing slightly (still inside the +8 px hysteresis band) stays in drawer.
        await page.setViewportSize({ width: 390, height: 642 });
        await page.waitForTimeout(200);
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
        // Growing clearly past measured need + 8 px switches to inline with both full rows visible.
        await page.setViewportSize({ width: 390, height: 662 });
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off', { timeout: 10_000 });
        const m = await measureLayout(page);
        expect(m.fullRows).toBeGreaterThanOrEqual(2);
        await policy('day boundary');
      } finally {
        await context.close();
      }
    }

    // 2. Wrapped class tags on the first row make two rows taller than the usual two: at 390×622 (~195 px under dock) the list goes to the drawer.
    {
      const wrappedItems: IncidentItem[] = [
        {
          ...sample,
          id: randomUUID(),
          start_us: nowUs - 5 * 60 * S,
          end_us: nowUs - 5 * 60 * S + 10 * S,
          activity_start_us: nowUs - 5 * 60 * S,
          activity_end_us: nowUs - 5 * 60 * S + 10 * S,
          classes: [1, 2, 301, 302, 303, 304, 305, 306, 307, 308, 309, 310, 311, 312],
        },
        {
          ...sample,
          id: randomUUID(),
          start_us: nowUs - 10 * 60 * S,
          end_us: nowUs - 10 * 60 * S + 10 * S,
          activity_start_us: nowUs - 10 * 60 * S,
          activity_end_us: nowUs - 10 * 60 * S + 10 * S,
          classes: [1],
        },
      ];
      const { context, page, policy } = await openViewport(browser, 390, 622, true);
      try {
        await mockTodayList(page, wrappedItems);
        await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed', { timeout: 10_000 });
        // Open the drawer and confirm the first row's tags actually wrapped taller than a normal single-line row.
        await page.locator('[data-events-drawer-handle]').click();
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
        const heights = await page.locator('[data-events-drawer-panel] [data-event-row]').evaluateAll((els) => els.map((e) => e.getBoundingClientRect().height));
        expect(heights[0]).toBeGreaterThan(heights[1] + 8);
        await page.keyboard.press('Escape');
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
        // Growing past measured need + 8 px switches back to inline and shows both rows fully.
        await page.setViewportSize({ width: 390, height: 690 });
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off', { timeout: 10_000 });
        expect((await measureLayout(page)).fullRows).toBeGreaterThanOrEqual(2);

        // Measure both widths in the open drawer, then repeat the resize with it closed and only enough height for
        // the wide rows. The closed handle must give way to the inline list when the tags take up fewer lines.
        const drawerNeed = () => page.locator('[data-events-drawer-panel]').evaluate((panel) => {
          const list = panel.querySelector('[data-events-list]')!;
          const scroll = panel.querySelector('[data-events-scroll]')!;
          const second = panel.querySelectorAll('[data-event-row]')[1];
          return 1 + second.getBoundingClientRect().bottom - list.getBoundingClientRect().top + scroll.scrollTop;
        });
        await page.setViewportSize({ width: 320, height: 530 });
        await page.locator('[data-events-drawer-handle]').click();
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
        const narrowNeed = await drawerNeed();
        const narrowDock = (await measureLayout(page)).dock!.h;
        await page.setViewportSize({ width: 550, height: 580 });
        await expect.poll(drawerNeed).toBeLessThan(narrowNeed - 16);
        const wideNeed = await drawerNeed();
        const wideDock = (await measureLayout(page)).dock!.h;
        await page.setViewportSize({ width: 320, height: 530 });
        await expect.poll(drawerNeed).toBeCloseTo(narrowNeed, 0);
        // Let the resize observer report the narrow rows before dismissing the drawer.
        await page.evaluate(() => new Promise<void>((resolve) => {
          requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
        }));
        await page.keyboard.press('Escape');
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
        await page.setViewportSize({ width: 550, height: Math.ceil(550 * 9 / 16 + wideDock + wideNeed + 8) });
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');
        expect((await measureLayout(page)).fullRows).toBeGreaterThanOrEqual(2);

        // Resizing from 550 px (drawer open) to 320 px with inline space strictly between
        // wideNeed + 8 and narrowNeed - 8 must keep the drawer open without flipping while measurements settle.
        const midSpace = (wideNeed + narrowNeed) / 2;
        expect(midSpace).toBeGreaterThan(wideNeed + 8);
        expect(midSpace).toBeLessThan(narrowNeed - 8);
        const midHeight = Math.round(320 * 9 / 16 + narrowDock + midSpace);
        await page.setViewportSize({ width: 550, height: 580 });
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed', { timeout: 10_000 });
        await page.locator('[data-events-drawer-handle]').click();
        await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
        await expect.poll(drawerNeed).toBeCloseTo(wideNeed, 0);
        await page.evaluate(() => new Promise<void>((resolve) => {
          requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
        }));
        await page.evaluate(() => {
          const w = window as Window & { __swDrawerStates?: string[]; __swDrawerObs?: MutationObserver };
          const root = document.querySelector('[data-camera-screen]')!;
          w.__swDrawerStates = [root.getAttribute('data-events-drawer') ?? ''];
          w.__swDrawerObs?.disconnect();
          const obs = new MutationObserver(() => {
            w.__swDrawerStates!.push(root.getAttribute('data-events-drawer') ?? '');
          });
          obs.observe(root, { attributes: true, attributeFilter: ['data-events-drawer'] });
          w.__swDrawerObs = obs;
        });
        await page.setViewportSize({ width: 320, height: midHeight });
        const sampled = await page.evaluate(async () => {
          const root = document.querySelector('[data-camera-screen]')!;
          const frames: string[] = [];
          for (let i = 0; i < 12; i++) {
            await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
            frames.push(root.getAttribute('data-events-drawer') ?? '');
          }
          const w = window as Window & { __swDrawerStates?: string[]; __swDrawerObs?: MutationObserver };
          w.__swDrawerObs?.disconnect();
          return { frames, mutations: w.__swDrawerStates ?? [] };
        });
        expect(sampled.mutations, 'drawer state must never flip while resizing 550->320').toEqual(['open']);
        expect(sampled.frames, 'drawer must stay open across settle frames').toEqual(Array(12).fill('open'));
        await policy('wrapped tags');
      } finally {
        await context.close();
      }
    }
  });

  test('lostpointercapture cancels an active drawer drag so a later drag follows and closes the drawer', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 4);
    const { context, page, policy } = await openViewport(browser, 390, 560, true);
    try {
      await mockTodayList(page, items);
      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await page.locator('[data-events-drawer-handle]').click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');

      const handle = page.locator('[data-events-drawer-close-handle]');
      const panel = page.locator('[data-events-drawer-panel]');
      const translation = () => panel.evaluate((element) => (element as HTMLElement).style.transform);
      await handle.evaluate((element) => {
        element.addEventListener('pointerdown', (event) => {
          element.dataset.dragPointer = String((event as PointerEvent).pointerId);
        }, { once: true });
      });
      await handle.hover();
      const box = (await handle.boundingBox())!;
      const x = box.x + box.width / 2;
      const y = box.y + box.height / 2;
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x, y + 24);
      await expect.poll(translation).toBe('translateY(24px)');
      await handle.evaluate((element) => {
        const pointer = Number(element.dataset.dragPointer);
        if (!element.hasPointerCapture(pointer)) throw new Error('The handle never captured the drag pointer');
        element.releasePointerCapture(pointer);
      });
      await page.mouse.move(x, y + 26);
      await expect.poll(translation).toBe('');
      await page.mouse.up();

      await handle.hover();
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x, y + 30);
      await expect.poll(translation).toBe('translateY(30px)');
      await page.mouse.move(x, y + 90);
      await page.mouse.up();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await policy('lostpointercapture');
    } finally {
      await context.close();
    }
  });

  test('phone Boxes dialog applies safe-area insets, and an only camera’s name is plain text', async ({ browser, browserName }) => {
    const current = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
    const originalName = current.value.value.name;
    await fixture.api('PUT', `/cameras/${id}`, { ...current.value.value, name: 'A' }, { 'If-Match': current.etag ?? '' });
    try {
      const { context, page, policy } = await openViewport(browser, 440, 760, true);
      try {
        await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
        await drawing(page);
        await expect(screen(page)).toHaveAttribute('data-phone-portrait', 'true');
        // The server's one camera: its name is plain text (camera-bars.spec has the button's size with two).
        await expect(page.locator('#camera-name')).toHaveText('A');
        await expect(page.locator('[data-switcher-button]')).toHaveCount(0);

        await page.locator('[data-more]').click();
        await page.locator('[data-more-boxes]').click();
        await expect(page.locator('[data-boxes-menu]')).toBeVisible();

        const top = browserName === 'chromium' ? 47 : 0;
        const bottom = browserName === 'chromium' ? 34 : 0;
        if (browserName === 'chromium') {
          const devtools = await context.newCDPSession(page);
          await devtools.send('Emulation.setSafeAreaInsetsOverride', { insets: { top, bottom } });
        }

        const insets = await page.evaluate(() => {
          const panel = document.querySelector<HTMLElement>('[data-boxes-menu]')!;
          const cs = getComputedStyle(panel);
          let topRule = '';
          let maxHeightRule = '';
          for (const sheet of document.styleSheets) {
            let rules: CSSRuleList;
            try { rules = sheet.cssRules; } catch { continue; }
            for (const rule of rules) {
              if (rule instanceof CSSStyleRule && panel.matches(rule.selectorText)) {
                if (rule.style.top) topRule = rule.style.top;
                if (rule.style.maxHeight) maxHeightRule = rule.style.maxHeight;
              }
            }
          }
          return {
            inlineTop: panel.style.top,
            inlineMaxHeight: panel.style.maxHeight,
            topRule,
            maxHeightRule,
            computedTop: cs.top,
            computedMaxHeight: cs.maxHeight,
          };
        });
        expect(insets.inlineTop).toBe('');
        expect(insets.inlineMaxHeight).toBe('');
        expect(insets.topRule).toContain('env(safe-area-inset-top)');
        expect(insets.maxHeightRule).toContain('env(safe-area-inset-top)');
        expect(insets.maxHeightRule).toContain('env(safe-area-inset-bottom)');
        expect(parseFloat(insets.computedTop)).toBeCloseTo(12 + top, 0);
        expect(parseFloat(insets.computedMaxHeight)).toBeCloseTo(760 - 24 - top - bottom, 0);
        await page.keyboard.press('Escape');
        await policy('insets and short name');
      } finally {
        await context.close();
      }
    } finally {
      const after = await fixture.api<Item_for_Camera>('GET', `/cameras/${id}`);
      await fixture.api('PUT', `/cameras/${id}`, { ...after.value.value, name: originalName }, { 'If-Match': after.etag ?? '' });
    }
  });

  test('Esc in an automatic Stream dialog over the open drawer returns focus to the drawer, then closes it', async ({ browser }) => {
    test.setTimeout(150_000);
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 4);
    // 3× DPR requests the main stream so swTestFailKeys: ['main'] triggers the codec fallback dialog.
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 560 }, deviceScaleFactor: 3 });
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    const page = await context.newPage();
    const policy = await watch(page);
    try {
      await mockIncidentsByRange(page, items);
      await page.addInitScript(() => { (window as Window & { swTestFailKeys?: string[] }).swTestFailKeys = ['main']; });

      let releaseMedia!: () => void;
      const mediaGate = new Promise<void>((resolve) => { releaseMedia = resolve; });
      await page.routeWebSocket(/\/v0\/media/, (ws) => {
        const server = ws.connectToServer();
        let released = false;
        const queued: Array<string | Buffer> = [];
        void mediaGate.then(() => {
          released = true;
          for (const msg of queued) ws.send(msg);
          queued.length = 0;
        });
        server.onMessage((message) => {
          if (released) ws.send(message);
          else queued.push(message);
        });
      });

      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      const handle = page.locator('[data-events-drawer-handle]');
      await expect(handle).toHaveText(`Events · ${items.length} today`, { timeout: 10_000 });
      await handle.click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      const personChip = page.locator('[data-events-drawer-panel] [data-class-chip="person"]');
      await personChip.focus();
      await expect(personChip).toBeFocused();

      releaseMedia();
      const note = page.locator('[data-stream-note="codec"]');
      await expect(note).toBeVisible({ timeout: 40_000 });
      await expect(note.locator('[data-stream-note-action="use-other"]')).toBeFocused();

      // First Esc closes the automatic Stream dialog and returns focus inside the open drawer.
      await page.keyboard.press('Escape');
      await expect(note).toHaveCount(0);
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(personChip).toBeFocused();

      // Second Esc closes the drawer and returns focus to its handle.
      await page.keyboard.press('Escape');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(handle).toBeFocused();

      await policy('stream dialog over drawer');
    } finally {
      await context.close();
    }
  });

  test('going back in history to remove panel=1 while the drawer is open focuses the Timeline button', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 4);
    const { context, page, policy } = await openViewport(browser, 390, 560, true);
    try {
      await mockIncidentsByRange(page, items);
      await page.goto(`${fixture.origin}/camera/${id}`);
      await drawing(page);
      // Held upright it opens with the timeline up: taken down, so this entry of the history has it down.
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');

      await page.evaluate((nextUrl) => {
        history.pushState(null, '', nextUrl);
        window.dispatchEvent(new PopStateEvent('popstate'));
      }, `/camera/${id}?panel=1`);
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');

      const handle = page.locator('[data-events-drawer-handle]');
      await expect(handle).toHaveText(`Events · ${items.length} today`, { timeout: 10_000 });
      await handle.click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(page.locator('[data-events-drawer-close-handle]')).toBeFocused();

      await page.goBack();
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');
      const timelineButton = page.locator('[data-timeline-button]');
      await expect(timelineButton).toBeFocused();
      await page.waitForTimeout(300);
      await expect(timelineButton).toBeFocused();

      await policy('history closes panel from drawer');
    } finally {
      await context.close();
    }
  });

  test('switching scrollbar mode while the drawer is open keeps usable row width equal in both placements', async ({ browserName }) => {
    test.skip(browserName !== 'chromium', 'WebKit does not restyle a scrollbar already shown when its style changes (it keeps taking no room), so the room cannot change in one page load there');
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 12).map((item, index) => ({
      ...item,
      classes: index >= 10 ? [2] : [1],
    }));
    const own = await chromium.launch({
      channel: 'chrome',
      ignoreDefaultArgs: ['--hide-scrollbars'],
      args: chromeLaunchOptions.args.map((arg) => arg.startsWith('--log-net-log=') ? arg.replace(/(\.json)?$/, '-scrollbars.json') : arg),
    });
    const context = await own.newContext({ ignoreHTTPSErrors: true, hasTouch: true, viewport: { width: 390, height: 560 }, bypassCSP: true });
    const roomStyle = (px: number) => px === 0
      ? '* { scrollbar-width: none !important; }'
      : `::-webkit-scrollbar { width: ${px}px; height: ${px}px; background: #222; } ::-webkit-scrollbar-thumb { background: #888; }`;
    try {
      await useLoopbackApp(context, fixture.origin);
      await context.addCookies([admin]);
      await context.addInitScript((text) => {
        const style = () => {
          const sheet = document.createElement('style');
          sheet.id = 'test-scrollbar';
          sheet.textContent = text;
          document.head.append(sheet);
        };
        if (document.head) style();
        else document.addEventListener('DOMContentLoaded', style);
      }, roomStyle(0));
      const page = await context.newPage();
      const errors: string[] = [];
      page.on('console', (message) => {
        if (message.type() === 'error') errors.push(`${message.text()} (${message.location().url})`);
      });
      page.on('pageerror', (error) => errors.push(error.message));

      const setRoom = (px: number) => page.evaluate((text) => { document.getElementById('test-scrollbar')!.textContent = text; }, roomStyle(px));
      const measured = () => page.evaluate(() => {
        const probe = document.createElement('div');
        probe.style.cssText = 'position: fixed; left: -200px; top: 0; width: 100px; height: 100px; overflow: scroll';
        document.body.append(probe);
        const width = probe.offsetWidth - probe.clientWidth;
        probe.remove();
        return width;
      });
      const drawerScrollState = () => page.locator('[data-events-drawer-panel] [data-events-scroll]').evaluate((el: HTMLElement) => ({
        clientWidth: el.clientWidth,
        gutter: getComputedStyle(el).scrollbarGutter,
        overflows: el.scrollHeight > el.clientHeight,
      }));
      const inlineScrollState = () => page.locator('[data-events] [data-events-scroll]').evaluate((el: HTMLElement) => ({
        clientWidth: el.clientWidth,
        gutter: getComputedStyle(el).scrollbarGutter,
        overflows: el.scrollHeight > el.clientHeight,
      }));

      await page.route('**/v0/incidents*', async (route) => {
        const url = new URL(route.request().url());
        const kinds = url.searchParams.get('kinds');
        const classesParam = url.searchParams.get('classes');
        const isListQuery = kinds === 'camera,left_object,object,object_removed' || (classesParam !== null && kinds === 'object');
        if (url.pathname === '/v0/incidents' && isListQuery) {
          const from = Number(url.searchParams.get('from_us') ?? '0');
          const to = Number(url.searchParams.get('to_us') ?? String(Number.MAX_SAFE_INTEGER));
          const wanted = classesParam ? new Set(classesParam.split(',').map(Number)) : null;
          const matched = items.filter((item) => item.start_us >= from && item.start_us < to && (!wanted || item.classes.some((c) => wanted.has(c))));
          await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: matched, next_cursor: null }) });
          return;
        }
        await route.continue();
      });

      await page.goto(`${fixture.origin}/camera/${id}?panel=1`);
      await drawing(page);
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');
      await page.locator('[data-events-drawer-handle]').click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(page.locator('[data-events-drawer-panel] [data-event-row]')).toHaveCount(items.length, { timeout: 10_000 });
      expect(await measured()).toBe(0);
      expect(await drawerScrollState()).toEqual({ clientWidth: 390, gutter: 'auto', overflows: true });

      // Turn classic scrollbars on while the drawer stays open: the room gauge detects the change and sets scrollbar-gutter: stable.
      await setRoom(15);
      expect(await measured()).toBe(15);
      await expect.poll(drawerScrollState).toEqual({ clientWidth: 375, gutter: 'stable', overflows: true });

      // Filtering to 2 Vehicle rows stops the drawer from scrolling once paging settles, yet usable row width stays 375 px (matching inline).
      await page.locator('[data-events-drawer-panel] [data-class-chip="vehicle"]').click();
      await expect(page.locator('[data-events-drawer-panel] [data-event-row]')).toHaveCount(2, { timeout: 10_000 });
      await expect(page.locator('[data-events-drawer-panel] [data-events-end]')).toBeVisible({ timeout: 10_000 });
      await expect.poll(drawerScrollState).toEqual({ clientWidth: 375, gutter: 'stable', overflows: false });
      const drawerNonOverflow = await drawerScrollState();

      // Clear filter and grow to inline layout (390×700, overflowing): inline usable row width equals the non-overflowing drawer's width.
      await page.locator('[data-events-drawer-panel] [data-class-chip="vehicle"]').click();
      await expect(page.locator('[data-events-drawer-panel] [data-event-row]')).toHaveCount(items.length, { timeout: 10_000 });
      await page.setViewportSize({ width: 390, height: 700 });
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off', { timeout: 10_000 });
      const inlineOverflow = await inlineScrollState();
      expect(inlineOverflow).toEqual({ clientWidth: 375, gutter: 'stable', overflows: true });
      expect(inlineOverflow.clientWidth).toBe(drawerNonOverflow.clientWidth);

      // Returning to overlay scrollbars drops the gutter and restores 390 px width.
      await setRoom(0);
      expect(await measured()).toBe(0);
      await expect.poll(inlineScrollState).toEqual({ clientWidth: 390, gutter: 'auto', overflows: true });
      expect(errors).toEqual([]);
    } finally {
      await context.close();
      await own.close();
    }
  });

  test('closing Keyboard shortcuts after history removed panel=1 from an open drawer focuses the Timeline button', async ({ browser }) => {
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const items = todayIncidents(info.now_us, 4);
    const { context, page, policy } = await openViewport(browser, 390, 560, true);
    try {
      await mockIncidentsByRange(page, items);
      await page.goto(`${fixture.origin}/camera/${id}`);
      await drawing(page);
      // Held upright it opens with the timeline up: taken down, so this entry of the history has it down.
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await page.keyboard.press('t');
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');

      await page.evaluate((nextUrl) => {
        history.pushState(null, '', nextUrl);
        window.dispatchEvent(new PopStateEvent('popstate'));
      }, `/camera/${id}?panel=1`);
      await expect(screen(page)).toHaveAttribute('data-panel', 'up');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'closed');

      const handle = page.locator('[data-events-drawer-handle]');
      await expect(handle).toHaveText(`Events · ${items.length} today`, { timeout: 10_000 });
      await handle.click();
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'open');
      await expect(page.locator('[data-events-drawer-close-handle]')).toBeFocused();

      // Open Keyboard shortcuts over the drawer, then go back in history to remove panel=1.
      await page.keyboard.press('?');
      await expect(page.locator('[data-keys-sheet]')).toBeVisible();
      await page.goBack();
      await expect(screen(page)).toHaveAttribute('data-panel', 'down');
      await expect(screen(page)).toHaveAttribute('data-events-drawer', 'off');
      await expect(page.locator('[data-keys-sheet]')).toBeVisible();

      // Closing the sheet puts focus on the Timeline button (not document.body).
      await page.keyboard.press('Escape');
      await expect(page.locator('[data-keys-sheet]')).toHaveCount(0);
      const timelineButton = page.locator('[data-timeline-button]');
      await expect(timelineButton).toBeFocused();
      await page.waitForTimeout(300);
      await expect(timelineButton).toBeFocused();

      await policy('shortcuts sheet closes after history removed panel');
    } finally {
      await context.close();
    }
  });
});
