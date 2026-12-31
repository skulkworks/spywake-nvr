import { expect, test, type Cookie } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

let fixture: RecorderFixture;
// The frame shows only when signed in; every context gets the same session cookie.
let cookie: Cookie;

test.beforeAll(async () => {
  fixture = await RecorderFixture.start(0);
  cookie = await fixture.sessionCookie();
});

test.afterAll(async () => {
  await fixture?.close();
});

test.beforeEach(async ({ context }) => {
  await useLoopbackApp(context, fixture.origin);
  await context.addCookies([cookie]);
});

test('loads every page address directly with its placeholder and zero CSP violations or console errors', async ({ page }) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => {
      violations.push(`${event.violatedDirective}: ${event.blockedURI}`);
    });
  });

  const addresses: { path: string; screen: string; heading: string; chrome: boolean }[] = [
    { path: '/', screen: 'grid', heading: 'Cameras', chrome: true },
    // Signed in, the sign-in address goes on to the grid.
    { path: '/sign-in', screen: 'grid', heading: 'Cameras', chrome: true },
    { path: '/camera/cam-1', screen: 'camera', heading: 'Camera', chrome: false },
    // An event link to a camera the server doesn't have says the event isn't available.
    { path: '/camera/cam-1?t=1765626195000000&ev=ev-1&panel=1', screen: 'camera', heading: 'This event isn’t available', chrome: false },
    { path: '/events', screen: 'events', heading: 'Events', chrome: true },
    { path: '/events?days=2026-12-13&classes=person,vehicle&cams=cam-1', screen: 'events', heading: 'Events', chrome: true },
    // Settings opens on its first section on a wide screen; an address it doesn't have says so inside it.
    { path: '/settings', screen: 'settings', heading: 'Cameras', chrome: true },
    { path: '/settings/cameras', screen: 'settings', heading: 'Cameras', chrome: true },
    { path: '/settings/device', screen: 'settings', heading: 'This device', chrome: true },
    { path: '/settings/devices/this', screen: 'settings', heading: 'Nothing in Settings at this address', chrome: true },
  ];

  await page.setViewportSize({ width: 1440, height: 900 });

  for (const { path, screen, heading, chrome } of addresses) {
    const response = await page.goto(fixture.origin + path);
    expect(response?.status(), path).toBe(200);
    expect(response?.headers()['content-security-policy'], path).toContain("style-src 'self'");
    expect(response?.headers()['content-security-policy'], path).toContain("img-src 'self'");

    await expect(page.locator(`main[data-screen="${screen}"]`), path).toBeVisible();
    await expect(page.getByRole('heading', { level: 1, name: heading }), path).toBeVisible();

    if (chrome) {
      await expect(page.locator('header.topbar'), path).toBeVisible();
    } else {
      await expect(page.locator('header.topbar'), path).toHaveCount(0);
      await expect(page.locator('nav.tabbar'), path).toHaveCount(0);
    }

    const domPolicy = await page.evaluate(() => ({
      violations: (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
      runtimeStyleEls: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(domPolicy, path).toEqual({
      violations: [],
      runtimeStyleEls: 0,
      badImages: 0,
    });
  }

  expect(consoleErrors).toEqual([]);
  expect(pageErrors).toEqual([]);
});

test('navigates between links without a page load and supports back, forward and not-found', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();

  // Stamp the window so any full document reload would clear it.
  await page.evaluate(() => {
    (window as Window & { __sameDocument?: number }).__sameDocument = 42;
  });

  const camerasLink = page.locator('header.topbar nav a', { hasText: 'Cameras' });
  const settingsLink = page.locator('header.topbar a[aria-label="Settings"]');
  await expect(camerasLink).toHaveAttribute('aria-current', 'page');
  await expect(settingsLink).not.toHaveAttribute('aria-current', 'page');

  // Without analysis there is no Events tab
  await expect(page.locator('header.topbar a', { hasText: 'Events' })).toHaveCount(0);

  await settingsLink.click();
  await expect(page).toHaveURL(fixture.origin + '/settings');
  await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
  await expect(settingsLink).toHaveAttribute('aria-current', 'page');
  await expect(camerasLink).not.toHaveAttribute('aria-current', 'page');
  expect(await page.evaluate(() => (window as Window & { __sameDocument?: number }).__sameDocument)).toBe(42);

  // Brand returns home without reload
  await page.locator('header.topbar a.brand').click();
  await expect(page).toHaveURL(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  expect(await page.evaluate(() => (window as Window & { __sameDocument?: number }).__sameDocument)).toBe(42);

  // Back and forward work without reload
  await page.goBack();
  await expect(page).toHaveURL(fixture.origin + '/settings');
  await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
  expect(await page.evaluate(() => (window as Window & { __sameDocument?: number }).__sameDocument)).toBe(42);

  await page.goForward();
  await expect(page).toHaveURL(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  expect(await page.evaluate(() => (window as Window & { __sameDocument?: number }).__sameDocument)).toBe(42);

  // Loading an unknown path directly into the application shows not-found with a link home.
  // (The recorder itself answers 404 JSON on non-page paths, so serve the entry document at /nope for this load.)
  await page.route(fixture.origin + '/nope', async (route) => {
    const entry = await route.fetch({ url: fixture.origin + '/' });
    await route.fulfill({ response: entry });
  });
  try {
    await page.goto(fixture.origin + '/nope');
    await expect(page.locator('main[data-screen="not-found"]')).toBeVisible();
    await expect(page.getByRole('heading', { level: 1, name: 'Nothing at this address' })).toBeVisible();
    await page.evaluate(() => {
      (window as Window & { __sameDocument?: number }).__sameDocument = 99;
    });
    await page.locator('main[data-screen="not-found"] a[href="/"]').click();
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    expect(await page.evaluate(() => (window as Window & { __sameDocument?: number }).__sameDocument)).toBe(99);
  } finally {
    await page.unroute(fixture.origin + '/nope');
  }
});

test('shows the bottom tab bar only under 600 px in portrait and keeps target sizes', async ({ page }) => {
  await page.goto(fixture.origin + '/');

  const cases: {
    width: number;
    height: number;
    expectTabBar: boolean;
    expectTopNav: boolean;
    expectedTopBarHeight: number;
    expectedLayout: string;
  }[] = [
    { width: 1440, height: 900, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 44, expectedLayout: 'wide' },
    { width: 820, height: 1180, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 44, expectedLayout: 'medium' },
    { width: 650, height: 900, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 44, expectedLayout: 'compact' },
    { width: 600, height: 900, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 44, expectedLayout: 'compact' },
    { width: 599, height: 900, expectTabBar: true, expectTopNav: false, expectedTopBarHeight: 44, expectedLayout: 'compact tab-bar' },
    { width: 390, height: 844, expectTabBar: true, expectTopNav: false, expectedTopBarHeight: 44, expectedLayout: 'compact tab-bar' },
    { width: 599, height: 400, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 36, expectedLayout: 'compact short' },
    { width: 700, height: 500, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 36, expectedLayout: 'short medium' },
    { width: 844, height: 390, expectTabBar: false, expectTopNav: true, expectedTopBarHeight: 36, expectedLayout: 'short medium' },
  ];

  for (const c of cases) {
    const label = `${c.width}x${c.height}`;
    await page.setViewportSize({ width: c.width, height: c.height });

    const frame = page.locator('.sw-frame');
    await expect(frame, label).toHaveAttribute('data-layout', c.expectedLayout);
    const layoutNames = c.expectedLayout.split(' ');
    expect(layoutNames.includes('tab-bar'), `${label} data-layout tab-bar`).toBe(c.expectTabBar);
    expect(layoutNames.includes('short'), `${label} data-layout short`).toBe(c.expectedTopBarHeight === 36);

    const topbar = page.locator('header.topbar');
    const topNav = page.locator('header.topbar nav.topbar-nav');
    const tabbar = page.locator('nav.tabbar');

    await expect(topbar, label).toBeVisible();
    const topbarBox = await topbar.boundingBox();
    expect(Math.round(topbarBox!.height), label).toBe(c.expectedTopBarHeight);

    if (c.expectTabBar) {
      await expect(tabbar, label).toBeVisible();
      // The top bar keeps Live, with no tab.
      await expect(topNav.locator('.tab').filter({ visible: true }), label).toHaveCount(0);
      // Without analysis the tab bar has Cameras and Settings only
      const links = tabbar.locator('a');
      await expect(links, label).toHaveCount(2);
      await expect(links.nth(0), label).toHaveAttribute('aria-current', 'page');
      for (let i = 0; i < 2; i++) {
        const box = await links.nth(i).boundingBox();
        expect(box!.width, `${label} tab ${i} width`).toBeGreaterThanOrEqual(44);
        expect(box!.height, `${label} tab ${i} height`).toBeGreaterThanOrEqual(44);
      }
      // Clicking Settings in the bottom tab bar switches route and updates aria-current
      await links.nth(1).click();
      await expect(page, label).toHaveURL(fixture.origin + '/settings');
      await expect(page.locator('main[data-screen="settings"]'), label).toBeVisible();
      await expect(links.nth(1), label).toHaveAttribute('aria-current', 'page');
      await expect(links.nth(0), label).not.toHaveAttribute('aria-current', 'page');
      await links.nth(0).click();
      await expect(page, label).toHaveURL(fixture.origin + '/');
      await expect(links.nth(0), label).toHaveAttribute('aria-current', 'page');
    } else {
      await expect(tabbar, label).toBeHidden();
      await expect(topNav, label).toBeVisible();
      const targets = topbar.locator('a');
      const count = await targets.count();
      expect(count, label).toBe(3); // brand, Cameras, Settings
      for (let i = 0; i < count; i++) {
        const box = await targets.nth(i).boundingBox();
        expect(box!.width, `${label} target ${i} width`).toBeGreaterThanOrEqual(32);
        expect(box!.height, `${label} target ${i} height`).toBeGreaterThanOrEqual(32);
      }
    }
  }
});

test('keeps a 36 px slim bar in short landscape and 44 px touch targets on touch devices', async ({ browser }) => {
  const context = await browser.newContext({
    ignoreHTTPSErrors: true,
    hasTouch: true,
    isMobile: true,
  });
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    const page = await context.newPage();

    // 844x390: slim 36 px top bar; tapping 3 px below the bar under Settings and under the brand lands on each link.
    await page.setViewportSize({ width: 844, height: 390 });
    await page.goto(fixture.origin + '/');
    const topbar = page.locator('header.topbar');
    await expect(topbar).toBeVisible();
    const slimBox = (await topbar.boundingBox())!;
    expect(Math.round(slimBox.height)).toBe(36);

    const settingsBox = (await page.locator('header.topbar a[aria-label="Settings"]').boundingBox())!;
    await page.touchscreen.tap(settingsBox.x + settingsBox.width / 2, slimBox.y + slimBox.height + 3);
    await expect(page).toHaveURL(fixture.origin + '/settings');
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();

    const brandBox = (await page.locator('header.topbar a.brand').boundingBox())!;
    await page.touchscreen.tap(brandBox.x + brandBox.width / 2, slimBox.y + slimBox.height + 3);
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();

    // 390x844: 44 px top bar and 44x44 touch targets in both bars.
    await page.setViewportSize({ width: 390, height: 844 });
    expect(Math.round((await topbar.boundingBox())!.height)).toBe(44);
    const portraitBrand = (await page.locator('header.topbar a.brand').boundingBox())!;
    expect(portraitBrand.width).toBeGreaterThanOrEqual(44);
    expect(portraitBrand.height).toBeGreaterThanOrEqual(44);
    const tabLinks = page.locator('nav.tabbar a');
    await expect(tabLinks).toHaveCount(2);
    for (let i = 0; i < 2; i++) {
      const box = (await tabLinks.nth(i).boundingBox())!;
      expect(box.width).toBeGreaterThanOrEqual(44);
      expect(box.height).toBeGreaterThanOrEqual(44);
    }

    // 820x1180: 44 px top bar and 44x44 touch targets for every top bar link.
    await page.setViewportSize({ width: 820, height: 1180 });
    expect(Math.round((await topbar.boundingBox())!.height)).toBe(44);
    const topLinks = topbar.locator('a');
    await expect(topLinks).toHaveCount(3);
    for (let i = 0; i < 3; i++) {
      const box = (await topLinks.nth(i).boundingBox())!;
      expect(box.width).toBeGreaterThanOrEqual(44);
      expect(box.height).toBeGreaterThanOrEqual(44);
    }
  } finally {
    await context.close();
  }
});

test('hides top bar and tab bar on the camera route at every size', async ({ page }) => {
  for (const [width, height] of [
    [1440, 900],
    [820, 1180],
    [390, 844],
    [844, 390],
  ]) {
    await page.setViewportSize({ width, height });
    await page.goto(fixture.origin + '/camera/front-porch');
    await expect(page.locator('main[data-screen="camera"]')).toBeVisible();
    await expect(page.locator('header.topbar')).toHaveCount(0);
    await expect(page.locator('nav.tabbar')).toHaveCount(0);
    const box = await page.locator('main[data-screen="camera"]').boundingBox();
    expect(Math.round(box!.width)).toBe(width);
    expect(Math.round(box!.height)).toBe(height);
  }
});

test('shows the unchanged diagnostics page at /#diagnostics', async ({ context, page }) => {
  // Diagnostics has its own sign-in form, shown only while signed out.
  await context.clearCookies();
  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => {
      violations.push(`${event.violatedDirective}: ${event.blockedURI}`);
    });
  });

  await page.goto(fixture.origin + '/#diagnostics');
  await expect(page.getByRole('heading', { level: 1, name: 'Spywake diagnostics' })).toBeVisible();
  await expect(page.getByLabel('Invitation')).toBeVisible();
  await expect(page.locator('header.topbar')).toHaveCount(0);
  await expect(page.locator('nav.tabbar')).toHaveCount(0);
  await expect(page.locator('[data-screen]')).toHaveCount(0);

  const violations = await page.evaluate(
    () => (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
  );
  expect(violations).toEqual([]);
  expect(pageErrors).toEqual([]);

  // Direct load of a diagnostics sub-fragment shows diagnostics; clearing the fragment returns to the frame.
  await page.goto(fixture.origin + '/#discovery');
  await expect(page.getByRole('heading', { level: 1, name: 'Spywake diagnostics' })).toBeVisible();
  await expect(page.locator('[data-screen]')).toHaveCount(0);

  await context.addCookies([cookie]);
  await page.evaluate(() => { location.hash = ''; });
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  await expect(page.locator('header.topbar')).toBeVisible();
});
