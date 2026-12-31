import { expect, test, type Browser, type Locator, type Page } from '@playwright/test';
import { RecorderFixture, useLoopbackApp } from './fixture';

// The recorder allows five redemptions a minute per address, counting every attempt, so each test gets its own
// recorder (no cameras) and never makes more than five.
let fixture: RecorderFixture;

test.beforeEach(async ({ context }) => {
  fixture = await RecorderFixture.start(0);
  await useLoopbackApp(context, fixture.origin);
});

test.afterEach(async () => {
  await fixture?.close();
});

const field = (scope: Page | Locator) => scope.getByRole('textbox', { name: 'Invitation code' });
const submit = (scope: Page | Locator) => scope.getByRole('button', { name: 'Sign in' });
const sheet = (page: Page) => page.getByRole('dialog', { name: 'You’ve been signed out' });

const WRONG = /^That code didn’t work\. Check it, or ask the owner for a new one: codes last five minutes\.$/;
const USED = /^That code has already been used\. Each code works once, so ask the owner for a new one\.$/;
const EXPIRED = /^That code has expired; codes last five minutes\. Ask the owner for a new one\.$/;
const UNREACHABLE = /^Can’t reach the server\. Check this device’s connection, then try again\.$/;
const WAIT = /^Too many tries\. Try again in (\d+) s\.$/;

/**
 * Records every WebSocket the page opens, from before the first page load, so a test can wait for the events socket
 * before it ends the session. A session ended while that socket is still connecting leaves the browser a refused or
 * abandoned handshake, which it reports on the console; that timing is not what these tests are about.
 */
async function watchSockets(page: Page) {
  await page.addInitScript(() => {
    const sockets: WebSocket[] = [];
    (window as Window & { __sockets?: WebSocket[] }).__sockets = sockets;
    const Native = window.WebSocket;
    window.WebSocket = class extends Native {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols);
        sockets.push(this);
      }
    };
  });
}

/** Resolves once the page's events socket is open. Needs `watchSockets` before the page loaded. */
async function eventsOpen(page: Page) {
  await page.waitForFunction(() => ((window as Window & { __sockets?: WebSocket[] }).__sockets ?? [])
    .some((socket) => socket.url.includes('/v0/events') && socket.readyState === WebSocket.OPEN));
}

/** Collects content-policy violations, page errors and console errors from before the first page load. */
async function watchPolicy(page: Page, expected: readonly number[]) {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (message) => {
    // The browser logs every failed request. Only the statuses this test expects, and only from this recorder's
    // API, are ignored; nothing else may reach the console.
    const failed = /^Failed to load resource: the server responded with a status of (\d{3})\b/.exec(message.text());
    const expectedFailure = failed !== null && expected.includes(Number(failed[1])) &&
      message.location().url.startsWith(fixture.origin + '/v0/');
    if (message.type() === 'error' && !expectedFailure) consoleErrors.push(`${message.text()} (${message.location().url})`);
  });
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as Window & { __cspViolations?: string[] }).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => {
      violations.push(`${event.violatedDirective}: ${event.blockedURI}`);
    });
  });
  return async (where: string) => {
    const dom = await page.evaluate(() => ({
      violations: (window as Window & { __cspViolations?: string[] }).__cspViolations ?? [],
      styleElements: document.querySelectorAll('style').length,
      badImages: [...document.querySelectorAll('img')].filter((img) => /^(data:|blob:)/.test(img.src)).length,
    }));
    expect(dom, where).toEqual({ violations: [], styleElements: 0, badImages: 0 });
    expect(consoleErrors, where).toEqual([]);
    expect(pageErrors, where).toEqual([]);
  };
}

/** The code must be in neither the address, any history entry we can reach, the page's storage nor its markup. */
async function expectCodeNowhere(page: Page, codes: string[]) {
  const visible = await page.evaluate(() => ({
    href: location.href,
    state: JSON.stringify(history.state),
    title: document.title,
    local: JSON.stringify(Object.entries(localStorage)),
    session: JSON.stringify(Object.entries(sessionStorage)),
    markup: document.documentElement.outerHTML,
    fields: [...document.querySelectorAll('input')].map((input) => input.value).join('\n'),
  }));
  // Walk back through every entry this tab has, then forward again to where we were.
  const start = page.url();
  const addresses = [start];
  for (let steps = 0; steps < 10; steps++) {
    const before = page.url();
    await page.goBack({ waitUntil: 'commit' }).catch(() => null);
    if (page.url() === before) break;
    addresses.push(page.url());
  }
  for (let steps = 1; steps < addresses.length; steps++) await page.goForward({ waitUntil: 'commit' });
  expect(page.url()).toBe(start);
  // Going back past this document and forward again reloads it: wait until it has drawn a screen again.
  await page.locator('main[data-screen]').first().waitFor();
  for (const code of codes) {
    for (const [name, value] of Object.entries(visible)) expect(value, name).not.toContain(code);
    for (const address of addresses) {
      expect(address).not.toContain(code);
      expect(decodeURIComponent(address)).not.toContain(code);
    }
  }
}

async function useInvitation(page: Page) {
  await page.getByRole('button', { name: 'Use an invitation code' }).click();
}

/** Submit and wait for the recorder's answer to the redemption. */
async function attempt(page: Page, scope: Page | Locator, code: string) {
  if (scope === page && !await field(page).isVisible()) {
    await useInvitation(page);
  }
  await field(scope).fill(code);
  const answered = page.waitForResponse((response) => response.url().endsWith('/v0/pairings/redeem'));
  await submit(scope).click();
  return answered;
}

/** Tab three times round the controls, then Shift+Tab three times back, checking which control has focus after each. */
async function expectTabCycle(page: Page, controls: Locator[]) {
  await controls[0].focus();
  for (let press = 1; press <= 3; press++) {
    await page.keyboard.press('Tab');
    await expect(controls[press % controls.length]).toBeFocused();
  }
  await controls[0].focus();
  for (let press = 1; press <= 3; press++) {
    await page.keyboard.press('Shift+Tab');
    await expect(controls[((-press % controls.length) + controls.length) % controls.length]).toBeFocused();
  }
}

async function expectSelectedAndFocused(input: Locator) {
  await expect(input).toBeFocused();
  const selection = await input.evaluate((element: HTMLInputElement) => [element.selectionStart, element.selectionEnd, element.value.length]);
  expect(selection[0]).toBe(0);
  expect(selection[1]).toBe(selection[2]);
}

function browserLabel(browser: Browser) {
  return browser.browserType().name() === 'webkit' ? 'Safari' : 'Chrome';
}

test('opens a camera address signed out, names a wrong code, and lands on that address after signing in', async ({ page, browser }) => {
  const policy = await watchPolicy(page, [401]);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(fixture.origin + '/camera/abc?t=5');
  await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5');
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in to this server' })).toBeVisible();
  await useInvitation(page);
  await expect(page.getByText('Paste the code the owner made for you under Settings → People → Sign In a New Device.')).toBeVisible();
  await expect(page.getByText('This browser stays signed in for 30 days, or 7 without use.')).toBeVisible();
  await expect(page.locator('header.topbar span.brand')).toBeVisible();
  await expect(page.locator('header.topbar nav, nav.tabbar')).toHaveCount(0);
  await expect(field(page)).toBeFocused();
  await policy('sign-in screen');

  const wrong = 'not-a-real-invitation-code';
  expect((await attempt(page, page, wrong)).status()).toBe(401);
  await expect(page.locator('.problem')).toHaveText(WRONG);
  await expect(field(page)).toHaveAttribute('aria-invalid', 'true');
  await expectSelectedAndFocused(field(page));
  await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5');

  // Spaces around a pasted code are dropped.
  const code = await fixture.invitation();
  expect((await attempt(page, page, `   ${code}  `)).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/camera/abc?t=5');
  await expect(page.locator('main[data-screen="camera"]')).toBeVisible();
  await expectCodeNowhere(page, [code, wrong]);
  await policy('after signing in');

  // The device was named from the browser and the system, without asking.
  const devices = await fixture.api<{ items: { value: { name: string } }[] }>('GET', '/devices');
  expect(devices.value.items.map((item) => item.value.name))
    .toContainEqual(expect.stringMatching(new RegExp(`^${browserLabel(browser)} on (Mac|Windows|Linux)$`)));
});

test('reloading the sign-in screen keeps the wanted address', async ({ page }) => {
  await page.goto(fixture.origin + '/camera/abc?t=5');
  await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5');
  await page.reload();
  await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5');
  await useInvitation(page);
  await expect(field(page)).toBeVisible();

  const code = await fixture.invitation();
  expect((await attempt(page, page, code)).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/camera/abc?t=5');
  await expect(page.locator('main[data-screen="camera"]')).toBeVisible();
  await expectCodeNowhere(page, [code]);
});

test('on the sign-in screen the brand cannot be followed, so the wanted address survives', async ({ page }) => {
  await page.goto(fixture.origin + '/camera/abc?t=5');
  const signIn = fixture.origin + '/sign-in?next=%2Fcamera%2Fabc%3Ft%3D5';
  await expect(page).toHaveURL(signIn);
  const brand = page.locator('header.topbar .brand');
  await expect(brand).toBeVisible();
  expect(await brand.evaluate((element) => element.closest('a') === null)).toBe(true);
  await expect(page.locator('header.topbar a')).toHaveCount(0);
  const before = await page.evaluate(() => history.length);
  await brand.click();
  await expect(page).toHaveURL(signIn);
  expect(await page.evaluate(() => history.length)).toBe(before);

  const code = await fixture.invitation();
  expect((await attempt(page, page, code)).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/camera/abc?t=5');
  await expect(page.locator('main[data-screen="camera"]')).toBeVisible();
  await expectCodeNowhere(page, [code]);
});

test('a wanted address that would leave the application means the grid', async ({ page }) => {
  const pageErrors: string[] = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.goto(fixture.origin + '/sign-in?next=%2F%09%2Fevil.com');
  await useInvitation(page);
  await expect(field(page)).toBeVisible();
  const code = await fixture.invitation();
  expect((await attempt(page, page, code)).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  expect(pageErrors).toEqual([]);
  await expectCodeNowhere(page, [code]);
});

test('names a used code and an expired code, and keeps the code for another try when the recorder is out of reach', async ({ page }) => {
  await page.goto(fixture.origin + '/');
  await expect(page).toHaveURL(fixture.origin + '/sign-in');

  const used = await fixture.invitation();
  await fixture.api('POST', '/pairings/redeem', { delivery: 'bearer', name: 'Another device', code: used }, {}, false);
  expect((await attempt(page, page, used)).status()).toBe(409);
  await expect(page.locator('.problem')).toHaveText(USED);
  await expectSelectedAndFocused(field(page));

  // The recorder answers an expired invitation exactly as a wrong one (401), so the expired answer is fulfilled here.
  await page.route(fixture.origin + '/v0/pairings/redeem', (route) => route.fulfill({
    status: 410, contentType: 'application/json', body: JSON.stringify({ code: 'expired', message: 'The invitation expired.' }),
  }));
  expect((await attempt(page, page, 'an-expired-code')).status()).toBe(410);
  await expect(page.locator('.problem')).toHaveText(EXPIRED);
  await expectSelectedAndFocused(field(page));
  await page.unroute(fixture.origin + '/v0/pairings/redeem');

  // Out of reach: the sentence says so, and the code stays in the field to try again as it is.
  const code = await fixture.invitation();
  await page.route(fixture.origin + '/v0/pairings/redeem', (route) => route.abort('connectionrefused'));
  await field(page).fill(code);
  await submit(page).click();
  await expect(page.locator('.problem')).toHaveText(UNREACHABLE);
  await expect(field(page)).toHaveValue(code);
  await expect(field(page)).toBeFocused();
  await page.unroute(fixture.origin + '/v0/pairings/redeem');

  const answered = page.waitForResponse((response) => response.url().endsWith('/v0/pairings/redeem'));
  await submit(page).click();
  expect((await answered).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  await expectCodeNowhere(page, [used, code]);
});

test('after too many attempts the recorder’s wait shows, counts down and keeps the button off', async ({ page }) => {
  await page.goto(fixture.origin + '/sign-in');
  await useInvitation(page);
  // Setting up the fixture used one of the five redemptions a minute; four wrong codes use the rest.
  for (let i = 0; i < 4; i++) expect((await attempt(page, page, `wrong-code-${i}`)).status()).toBe(401);
  const limited = await attempt(page, page, 'wrong-code-4');
  expect(limited.status()).toBe(429);
  const retryAfter = Number(limited.headers()['retry-after']);
  expect(retryAfter).toBeGreaterThan(0);

  await expect(page.locator('.problem')).toHaveText(WAIT);
  const first = Number(WAIT.exec((await page.locator('.problem').textContent())!.trim())![1]);
  expect(first).toBeLessThanOrEqual(retryAfter);
  expect(first).toBeGreaterThan(retryAfter - 3);
  await expect(submit(page)).toBeDisabled();
  await expect(field(page)).toBeFocused();
  // Editing the code does not lift the wait.
  await field(page).fill('another-code');
  await expect(page.locator('.problem')).toHaveText(WAIT);
  await expect(page.locator('.problem')).not.toHaveText(new RegExp(`in ${first} s`), { timeout: 3_000 });
  await expect(submit(page)).toBeDisabled();
  await expect(page.locator('.problem')).not.toContainText('rate_limited');
});

test('the wait ends on time and the button comes back', async ({ page }) => {
  // A real wait is a whole minute; a fulfilled 429 with a three-second Retry-After shows its end.
  await page.goto(fixture.origin + '/sign-in');
  await useInvitation(page);
  await page.route(fixture.origin + '/v0/pairings/redeem', (route) => route.fulfill({
    status: 429, contentType: 'application/json', headers: { 'Retry-After': '3' },
    body: JSON.stringify({ code: 'rate_limited', message: 'Too many redemptions.' }),
  }));
  await attempt(page, page, 'any-code');
  // The visible sentence counts down; what a screen reader is given is the first count, then the end of the wait.
  const spoken = page.locator('[aria-live]');
  await expect(spoken).toHaveCount(1);
  await expect(page.locator('.problem')).toHaveText('Too many tries. Try again in 3 s.');
  await expect(page.locator('.problem')).toHaveAttribute('aria-hidden', 'true');
  await expect(spoken).toHaveText('Too many tries. Try again in 3 s.');
  await expect(submit(page)).toBeDisabled();
  await expect(page.locator('.problem')).toHaveText('Too many tries. Try again in 2 s.');
  await expect(spoken).toHaveText('Too many tries. Try again in 3 s.');
  await expect(page.locator('.problem')).toHaveText('Too many tries. Try again in 1 s.');
  await expect(spoken).toHaveText('Too many tries. Try again in 3 s.');
  await expect(submit(page)).toBeEnabled({ timeout: 3_000 });
  await expect(page.locator('.problem')).toHaveText('');
  await expect(spoken).toHaveText('You can try again now.');
  await page.unroute(fixture.origin + '/v0/pairings/redeem');

  const code = await fixture.invitation();
  expect((await attempt(page, page, code)).status()).toBe(201);
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  await expectCodeNowhere(page, [code]);
});

test('signed in, the sign-in address goes on to the grid', async ({ page, context }) => {
  await context.addCookies([await fixture.sessionCookie()]);
  await page.goto(fixture.origin + '/sign-in');
  await expect(page).toHaveURL(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  await expect(field(page)).toHaveCount(0);

  await page.goto(fixture.origin + '/sign-in?next=%2Fsettings%2Fdevices');
  await expect(page).toHaveURL(fixture.origin + '/settings/devices');
  await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
});

test('signed out while using it, the sheet comes up over the same address and signing in there returns to it', async ({ page, browser }) => {
  const policy = await watchPolicy(page, [401, 429]);
  await watchSockets(page);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(fixture.origin + '/camera/abc?panel=1');
  const first = await fixture.invitation();
  expect((await attempt(page, page, first)).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/camera/abc?panel=1');
  await expect(page.locator('main[data-screen="camera"]')).toBeVisible();

  // End the session on the recorder, then cause a call: the application checks /session when the page is shown again.
  // Not before the events socket is open: opened after the device is gone, it would be refused and Chrome would
  // report the refused handshake on the console.
  await eventsOpen(page);
  const devices = await fixture.api<{ items: { id: string; value: { name: string } }[] }>('GET', '/devices');
  const device = devices.value.items.find((item) => item.value.name.startsWith(browserLabel(browser) + ' on '));
  expect(device).toBeDefined();
  await fixture.api('DELETE', '/devices/' + device!.id);
  const checked = page.waitForResponse((response) => response.url().endsWith('/v0/session'));
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  expect((await checked).status()).toBe(401);

  await expect(sheet(page)).toBeVisible();
  await expect(sheet(page)).toContainText('This browser was removed from the server, or the session ran out. Sign in again to come back here.');
  await expect(field(sheet(page))).toHaveAttribute('placeholder', 'Paste the code');
  await expect(field(sheet(page))).toHaveAccessibleName('Invitation code');
  await expect(page).toHaveURL(fixture.origin + '/camera/abc?panel=1');
  await expect(field(sheet(page))).toBeFocused();

  // The screen behind cannot be operated: it is inert, a click on it lands on the dimmed layer, and Tab stays in the sheet.
  const behind = page.locator('main[data-screen="camera"]');
  expect(await behind.evaluate((element) => element.closest('[inert]') !== null)).toBe(true);
  const box = (await behind.boundingBox())!;
  const hit = await page.evaluate(([x, y]) => document.elementFromPoint(x, y)?.closest('main') === null, [box.x + 20, box.y + 20]);
  expect(hit).toBe(true);
  await page.mouse.click(box.x + 20, box.y + 20);
  await expect(sheet(page)).toBeVisible();
  await field(sheet(page)).fill('x');
  // Tab past the last control and Shift+Tab past the first both wrap inside the sheet.
  await expectTabCycle(page, [field(sheet(page)), submit(sheet(page)), sheet(page).getByRole('link', { name: 'Use email and password' })]);
  await page.keyboard.press('Escape');
  await expect(sheet(page)).toBeVisible();
  // Tab with Ctrl or Meta held belongs to the browser and the system, so the sheet leaves it alone. With Option it is
  // how Safari's Tab reaches a button, so that goes round the sheet too.
  const prevented = await page.evaluate(() => [{}, { ctrlKey: true }, { metaKey: true }, { altKey: true }].map((held) => {
    const event = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true, ...held });
    document.activeElement!.dispatchEvent(event);
    return event.defaultPrevented;
  }));
  expect(prevented).toEqual([true, false, false, true]);

  // During an invitation wait, the email option and invitation field remain reachable.
  // (The recorder's own wait is a minute; a fulfilled 429 keeps this short.)
  await page.route(fixture.origin + '/v0/pairings/redeem', (route) => route.fulfill({
    status: 429, contentType: 'application/json', headers: { 'Retry-After': '4' },
    body: JSON.stringify({ code: 'rate_limited', message: 'Too many redemptions.' }),
  }));
  await attempt(page, sheet(page), 'any-code');
  await expect(submit(sheet(page))).toBeDisabled();
  await expectTabCycle(page, [field(sheet(page)), sheet(page).getByRole('link', { name: 'Use email and password' })]);
  await page.unroute(fixture.origin + '/v0/pairings/redeem');
  await policy('with the sheet up');
  await expect(submit(sheet(page))).toBeEnabled({ timeout: 6_000 });

  const second = await fixture.invitation();
  expect((await attempt(page, sheet(page), second)).status()).toBe(201);
  await expect(sheet(page)).toHaveCount(0);
  await expect(page).toHaveURL(fixture.origin + '/camera/abc?panel=1');
  await expect(behind).toBeVisible();
  expect(await behind.evaluate((element) => element.closest('[inert]') === null)).toBe(true);
  await expect(behind).toBeFocused();
  await expectCodeNowhere(page, [first, second]);
  await policy('after signing in from the sheet');
});

test('focus returns to the top-bar control it was on when the session ended', async ({ page, context }) => {
  await context.addCookies([await fixture.sessionCookie()]);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(fixture.origin + '/');
  const settings = page.locator('header.topbar a[aria-label="Settings"]');
  await settings.focus();
  await expect(settings).toBeFocused();

  await page.evaluate(() => window.dispatchEvent(new Event('sw-media-signed-out')));
  await expect(sheet(page)).toBeVisible();
  await expect(field(sheet(page))).toBeFocused();

  const code = await fixture.invitation();
  expect((await attempt(page, sheet(page), code)).status()).toBe(201);
  await expect(sheet(page)).toHaveCount(0);
  await expect(page).toHaveURL(fixture.origin + '/');
  await expect(settings).toBeFocused();
  await expectCodeNowhere(page, [code]);
});

test('Back to the sign-in address with the sheet up shows the sign-in screen, and signing in goes on to the wanted address', async ({ page, context }) => {
  await context.addCookies([await fixture.sessionCookie()]);
  await page.goto(fixture.origin + '/');
  await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  // A sign-in address earlier in this tab's history (pushed directly: nothing in the application adds one).
  await page.evaluate(() => {
    history.replaceState(null, '', '/sign-in?next=%2Fsettings');
    history.pushState(null, '', '/');
  });
  await page.evaluate(() => window.dispatchEvent(new Event('sw-media-signed-out')));
  await expect(sheet(page)).toBeVisible();

  await page.goBack();
  await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fsettings');
  await expect(sheet(page)).toHaveCount(0);
  await useInvitation(page);
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in to this server' })).toBeVisible();
  await expect(field(page)).toBeFocused();

  const code = await fixture.invitation();
  expect((await attempt(page, page, code)).status()).toBe(201);
  await expect(page).toHaveURL(fixture.origin + '/settings');
  await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
  await expectCodeNowhere(page, [code]);
});

test('the sign-in screen and the sheet fit a phone held either way, with 44 px targets for a finger', async ({ browser }) => {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true });
  try {
    await useLoopbackApp(context, fixture.origin);
    const page = await context.newPage();
    const policy = await watchPolicy(page, [401]);
    // The session below is ended only once the events socket is open: WebKit logs a console error for a socket
    // closed while it is still connecting, and when exactly the sheet comes up is not what this test is about.
    await watchSockets(page);

    /** Each part can be scrolled fully into view, and nothing sticks out sideways. */
    async function reachable(parts: Locator[], width: number, height: number) {
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      for (const part of parts) {
        await part.scrollIntoViewIfNeeded();
        const box = (await part.boundingBox())!;
        expect(box.x).toBeGreaterThanOrEqual(0);
        expect(box.y).toBeGreaterThanOrEqual(0);
        expect(box.x + box.width).toBeLessThanOrEqual(width + 0.5);
        expect(box.y + box.height).toBeLessThanOrEqual(height + 0.5);
      }
    }
    async function tall(part: Locator) {
      expect((await part.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    }

    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(fixture.origin + '/');
    await expect(page).toHaveURL(fixture.origin + '/sign-in');
    await useInvitation(page);
    const screen = [
      page.getByRole('heading', { name: 'Sign in to this server' }),
      page.getByText('Paste the code'), field(page), submit(page),
      page.getByText('This browser stays signed in'),
    ];
    await tall(field(page));
    await tall(submit(page));
    await reachable(screen, 390, 844);
    await expect(field(page)).toHaveAttribute('placeholder', 'Paste the code');
    // No room is kept for a tab bar that is not there: the panel sits in the middle of the screen below the bar.
    await expect(page.locator('nav.tabbar')).toBeHidden();
    const middle = await page.locator('main[data-screen="sign-in"]').evaluate((element) => {
      const main = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      const panel = element.querySelector('.si-card')!.getBoundingClientRect();
      return {
        padding: [parseFloat(style.paddingTop), parseFloat(style.paddingBottom)],
        offset: (panel.top + panel.bottom) / 2 - (main.top + main.bottom) / 2,
      };
    });
    expect(Math.abs(middle.padding[0] - middle.padding[1])).toBeLessThanOrEqual(2);
    expect(Math.abs(middle.offset)).toBeLessThanOrEqual(2);

    await page.setViewportSize({ width: 844, height: 390 });
    await reachable(screen, 844, 390);
    // Even scrolled to the top, the heading starts below the bar, not above the scrolled area.
    await page.locator('main[data-screen="sign-in"]').evaluate((element) => { element.scrollTop = 0; });
    const bar = (await page.locator('header.topbar').boundingBox())!;
    expect((await screen[0].boundingBox())!.y).toBeGreaterThanOrEqual(bar.y + bar.height);
    await policy('sign-in screen on a phone');

    await page.setViewportSize({ width: 390, height: 844 });
    const code = await fixture.invitation();
    await field(page).fill(code);
    await submit(page).tap();
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    await expectCodeNowhere(page, [code]);

    // The media worker's signed-out report brings the sheet up as a 401 would.
    await eventsOpen(page);
    await page.evaluate(() => window.dispatchEvent(new Event('sw-media-signed-out')));
    await expect(sheet(page)).toBeVisible();
    const sheetParts = [
      sheet(page).getByRole('heading', { name: 'You’ve been signed out' }), field(sheet(page)), submit(sheet(page)),
    ];
    await tall(field(sheet(page)));
    await tall(submit(sheet(page)));
    await reachable(sheetParts, 390, 844);

    // A tap on the tab bar behind the sheet does nothing.
    const settings = (await page.locator('nav.tabbar a[href="/settings"]').boundingBox())!;
    await page.touchscreen.tap(settings.x + settings.width / 2, settings.y + settings.height / 2);
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(sheet(page)).toBeVisible();

    await page.setViewportSize({ width: 844, height: 390 });
    await reachable(sheetParts, 844, 390);
    await policy('sheet on a phone');
  } finally {
    await context.close();
  }
});
