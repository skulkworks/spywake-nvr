import { randomUUID } from 'node:crypto';
import { createServer } from 'node:http';
import { expect, test, type Locator } from '@playwright/test';
import { RecorderFixture, until, useLoopbackApp } from './fixture';

// Keep credentials and emailed links out of Playwright's request trace and artifact store.
test.use({ trace: 'off' });

test('an admin sets a password, signs in with it, and resets it from a captured email link', async ({ context, page }) => {
  const emails: { to: string[]; subject: string; text: string }[] = [];
  const mail = createServer(async (request, reply) => {
    const parts: Buffer[] = [];
    for await (const part of request) parts.push(part);
    if (request.url !== '/emails' || request.headers.authorization !== 'Bearer fixture-key') {
      reply.writeHead(400).end();
      return;
    }
    emails.push(JSON.parse(Buffer.concat(parts).toString()));
    reply.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({ id: 'captured' }));
  });
  await new Promise<void>((resolve) => mail.listen(0, '127.0.0.1', resolve));
  const address = mail.address();
  if (!address || typeof address === 'string') throw new Error('No loopback mail address.');
  let fixture: RecorderFixture | undefined;
  try {
    fixture = await RecorderFixture.start(0, "mixed", false, false, false, { serverEnv: { SW_TEST_EMAIL_API: `http://127.0.0.1:${address.port}` } });
    const origin = fixture.origin;
    await useLoopbackApp(context, origin);
    const receiver = randomUUID();
    await fixture.api('PUT', `/notification-channels/${receiver}`, {
      name: 'Fixture email', type: 'email', settings: {
        email: { method: 'resend', api_key: 'fixture-key', from: 'sender@example.test', to: 'other@example.test' },
      },
    }, { 'If-None-Match': '*' });
    await context.addCookies([await fixture.sessionCookie()]);
    await page.goto(origin + '/settings/server');
    await page.getByLabel('Send account emails with').selectOption({ label: 'Fixture email' });
    await expect(page.getByRole('status').filter({ hasText: 'Account email sender saved.' })).toBeVisible();

    const user = (await fixture.api<{ user_id: string }>('GET', '/session')).value.user_id;
    await page.goto(origin + '/settings/people/' + user);
    const email = 'owner@example.test';
    const password = 'fixture long password';
    await page.getByRole('textbox', { name: 'Email', exact: true }).fill(email);
    const updated = page.waitForResponse((result) => result.url().endsWith('/users/' + user) && result.request().method() === 'PUT');
    await page.getByRole('button', { name: 'Save Email' }).click();
    expect((await updated).status()).toBe(200);
    await page.getByRole('button', { name: 'Set Password…' }).click();
    await page.getByLabel('New password').fill(password);
    await page.getByRole('button', { name: 'Save Password' }).click();
    await expect(page.getByText('Password set.')).toBeVisible();

    async function signOut() {
      await page.goto(origin + '/settings/device');
      await page.locator('[data-sign-out-here]').click();
      await page.getByRole('dialog').getByRole('button', { name: 'Sign Out' }).click();
      await page.getByRole('heading', { name: 'Sign in to this server' }).waitFor();
    }

    async function emailSignIn(password: string) {
      const before = emails.length;
      await page.getByLabel('Email', { exact: true }).fill(email.toUpperCase());
      await page.getByLabel('Password', { exact: true }).fill(password);
      await page.getByRole('button', { name: 'Sign in', exact: true }).click();
      const mail = await until(async () => emails.slice(before).find((item) => item.subject.startsWith('Your sign-in code for ')));
      expect(mail.to).toEqual([email]);
      await page.getByLabel('Email code').fill(mail.text.match(/sign-in code is (\d{6})/)![1]);
      await page.getByRole('button', { name: 'Verify', exact: true }).click();
      await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
    }

    await signOut();
    await emailSignIn(password);
    const notice = await until(async () => emails.find((email) => email.subject.startsWith('New sign-in to ')));
    expect(notice.to).toEqual([email]);
    expect(notice.text).toContain('Away from home');

    await signOut();
    await page.getByRole('button', { name: 'Forgot password?' }).click();
    await page.getByLabel('Email', { exact: true }).fill(email);
    await page.getByRole('button', { name: 'Send reset link' }).click();
    await expect(page.getByRole('status').filter({ hasText: 'If that address has an account' })).toBeVisible();
    const reset = await until(async () => emails.find((email) => email.subject.startsWith('Reset your password for ')));
    expect(reset.to).toEqual([email]);
    const url = new URL(reset.text.match(/https:\/\/[^\s]+\/password\/reset#[A-Za-z0-9_-]+/)![0]);
    expect(url.origin).toBe(origin);
    await page.goto(url.href);
    await expect(page).toHaveURL(origin + '/password/reset');
    const next = 'new fixture password';
    await page.getByLabel('New password').fill(next);
    await page.getByRole('button', { name: 'Save password and sign in' }).click();
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();

    await signOut();
    await emailSignIn(next);
  } finally {
    await fixture?.close();
    await new Promise<void>((resolve) => mail.close(() => resolve()));
  }
});

test('the sign-in card shows and hides the password, and stays readable to a password manager', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.goto(fixture.origin + '/sign-in');
    const card = page.locator('main[data-screen="sign-in"] .si-card');
    await expect(card.locator('[data-brand-mark]')).toBeVisible();
    const email = page.getByLabel('Email', { exact: true });
    const password = page.getByLabel('Password', { exact: true });
    const eye = page.getByRole('button', { name: 'Show password' });
    await expect(email).toHaveAttribute('autocomplete', 'username');
    await expect(email).toHaveAttribute('placeholder', 'you@example.com');
    await expect(password).toHaveAttribute('autocomplete', 'current-password');
    await expect(password).toHaveAttribute('placeholder', 'Enter password');

    // The label is over the left edge of its field, and every field and the eye can be hit with a finger.
    const at = async (part: Locator) => (await part.boundingBox())!;
    expect((await at(card.getByText('Email', { exact: true }))).x).toBe((await at(email)).x);
    for (const part of [email, password, eye]) expect((await at(part)).height).toBeGreaterThanOrEqual(44);
    expect((await at(eye)).width).toBe(44);

    // The eye changes how the same field is drawn: what was typed, the caret and the focus stay.
    await email.fill('person@example.test');
    await password.pressSequentially('fixture password');
    await password.press('ArrowLeft');
    const field = (await password.elementHandle())!;
    await expect(eye).toHaveAttribute('aria-pressed', 'false');
    await eye.click();
    await expect(password).toHaveAttribute('type', 'text');
    await expect(eye).toHaveAttribute('aria-pressed', 'true');
    await expect(eye).toHaveAttribute('title', 'Hide password');
    await expect(password).toBeFocused();
    await page.keyboard.type('!');
    await expect(password).toHaveValue('fixture passwor!d');
    expect(await field.evaluate((element) => element.isConnected)).toBe(true);

    // Submitting hides it again: password managers read the field's type when they offer to save.
    let sent: unknown;
    await page.route(fixture.origin + '/v0/sign-in', (route) => {
      sent = route.request().postDataJSON();
      return route.fulfill({ status: 401, json: { code: 'unauthenticated', message: '' } });
    });
    await password.press('Enter');
    await expect(password).toHaveAttribute('type', 'password');
    expect(sent).toMatchObject({ email: 'person@example.test', password: 'fixture passwor!d' });

    // The failure stands above the main button, the password is ready to type again, and typing clears the words.
    const failure = card.locator('.si-message');
    await expect(failure).toHaveText('The email address or password didn’t work.');
    await expect(page.getByRole('status')).toHaveText('The email address or password didn’t work.');
    expect((await at(failure)).y).toBeLessThan((await at(page.getByRole('button', { name: 'Sign in', exact: true }))).y);
    await expect(password).toBeFocused();
    await password.press('x');
    await expect(failure).toHaveCount(0);
  } finally {
    await fixture.close();
  }
});

test('each step of the sign-in card has its own title, takes the focus, and puts an error with its field', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    const title = (name: string) => page.getByRole('heading', { level: 1, name });
    const foot = page.getByText('This browser stays signed in for 30 days, or 7 without use.');
    await page.goto(fixture.origin + '/sign-in');
    await expect(title('Sign in to this server')).toBeVisible();
    await expect(foot).toBeVisible();
    await expect(page.getByLabel('Email', { exact: true })).toBeFocused();

    await page.getByRole('button', { name: 'Forgot password?' }).click();
    await expect(title('Reset your password')).toBeVisible();
    await expect(page.getByLabel('Email', { exact: true })).toBeFocused();
    // Asking for a link signs nobody in.
    await expect(foot).toHaveCount(0);
    await page.getByRole('button', { name: 'Back to sign in' }).click();
    await expect(page.getByLabel('Email', { exact: true })).toBeFocused();

    await page.route(fixture.origin + '/v0/sign-in', (route) => route.fulfill({ status: 202, json: { challenge: 'fixture' } }));
    await page.route(fixture.origin + '/v0/sign-in/verify', (route) => route.fulfill({ status: 401, json: { code: 'unauthenticated', message: '' } }));
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await expect(title('Check your email')).toBeVisible();
    const code = page.getByLabel('Email code');
    await expect(code).toBeFocused();
    await expect(code).toHaveAttribute('autocomplete', 'one-time-code');
    await code.fill('123456');
    await code.press('Enter');
    await expect(code).toHaveAttribute('aria-invalid', 'true');
    await expect(code).toHaveAccessibleDescription('That code didn’t work. Check it or start again for a new one.');
    await expect(code).toBeFocused();

    await page.route(fixture.origin + '/v0/password/complete', (route) => route.fulfill({
      status: 400, json: { code: 'invalid_request', message: '', reason: 'short_password' },
    }));
    await page.goto(fixture.origin + '/password/setup#' + 'A'.repeat(43));
    await expect(title('Set up your password')).toBeVisible();
    const chosen = page.getByLabel('New password');
    await expect(chosen).toHaveAttribute('autocomplete', 'new-password');
    await chosen.fill('fixture password');
    await page.getByRole('button', { name: 'Save password and sign in' }).click();
    await expect(chosen).toHaveAttribute('aria-invalid', 'true');
    await expect(page.locator('.si-card').getByText('Use at least 10 characters.').and(page.locator('.si-message *'))).toBeVisible();
    // Neither what was said nor what was typed on the link's form goes along to sign in.
    await chosen.fill('fixture password');
    await page.getByRole('button', { name: 'Show password' }).click();
    await expect(chosen).toHaveAttribute('type', 'text');
    await page.getByRole('link', { name: 'Back to sign in' }).click();
    await expect(title('Sign in to this server')).toBeVisible();
    const password = page.getByLabel('Password', { exact: true });
    await expect(password).toHaveValue('');
    await expect(password).toHaveAttribute('type', 'password');
    await expect(password).toHaveAttribute('aria-invalid', 'false');
    await expect(page.getByLabel('Email', { exact: true })).toBeFocused();
  } finally {
    await fixture.close();
  }
});

test('the password sign-in pause leaves password recovery available', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.route(fixture.origin + '/v0/sign-in', (route) => route.fulfill({
      status: 429, headers: { 'Retry-After': '900' }, json: { code: 'rate_limited', message: 'Too many attempts.' },
    }));
    await page.route(fixture.origin + '/v0/password/forgot', (route) => route.fulfill({
      status: 429, headers: { 'Retry-After': '60' }, json: { code: 'rate_limited', message: 'Too many requests.' },
    }));
    await page.goto(fixture.origin + '/sign-in');
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await expect(page.getByRole('status')).toContainText('900 seconds');
    // The words on the card count down; what a screen reader hears doesn't change.
    await expect(page.locator('.si-message')).toHaveText(/Try again in 89\d seconds\.$/);
    await expect(page.getByRole('status')).toContainText('900 seconds');
    await page.getByRole('button', { name: 'Forgot password?' }).click();
    const send = page.getByRole('button', { name: 'Send reset link' });
    await expect(send).toBeEnabled({ timeout: 1000 });
    await send.click();
    await expect(page.getByRole('status')).toContainText('60 seconds');
    await expect(send).toBeDisabled();
    await page.getByRole('button', { name: 'Back to sign in' }).click();
    await expect(page.getByRole('button', { name: 'Sign in', exact: true })).toBeDisabled();
  } finally {
    await fixture.close();
  }
});

test('the expired-session dialog offers email sign-in and preserves the current address', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    const address = fixture.origin + '/settings/device';
    await page.goto(address);
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
    const id = await page.evaluate(async () => (await (await fetch('/v0/session')).json()).principal_id as string);
    await fixture.api('DELETE', '/devices/' + id);
    await page.evaluate(() => window.dispatchEvent(new Event('sw-media-signed-out')));
    const emailSignIn = page.getByRole('dialog').getByRole('link', { name: 'Use email and password' });
    await expect(emailSignIn).toBeVisible({ timeout: 1000 });
    await emailSignIn.click();
    await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fsettings%2Fdevice');
    await page.route(fixture.origin + '/v0/sign-in', async (route) => {
      await context.addCookies([await fixture.sessionCookie()]);
      await route.fulfill({ status: 201, json: {} });
    });
    await page.getByLabel('Email', { exact: true }).fill('person@example.test');
    await page.getByLabel('Password', { exact: true }).fill('fixture password');
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await expect(page).toHaveURL(address);
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
  } finally {
    await fixture.close();
  }
});

const ticketFailure = 'This sign-in link has expired. Open it again from where you started.';

function watchTicketFragment() {
  const fetch = window.fetch;
  window.fetch = (input, init) => {
    if (String(input).endsWith('/v0/sign-in/local-ticket')) {
      document.documentElement.dataset.hashAtRedeem = location.hash;
    }
    return fetch(input, init);
  };
}

test('a refused local link leaves the normal invitation sign-in usable', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    const link = await fixture.signInLink();
    await page.addInitScript(watchTicketFragment);

    await page.goto(link);
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('html')).toHaveAttribute('data-hash-at-redeem', '');

    await context.clearCookies();
    await page.goto(link);
    await expect(page).toHaveURL(fixture.origin + '/sign-in');
    await expect(page.getByRole('status').filter({
      hasText: ticketFailure,
    })).toBeVisible();
    await expect(page.getByLabel('Password', { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Use an invitation code' }).click();
    await page.getByLabel('Invitation code').fill(await fixture.invitation());
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    await expect(page).toHaveURL(fixture.origin + '/');
  } finally {
    await fixture.close();
  }
});

test('a link pasted into an open sign-in tab redeems without reloading the page', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.addInitScript(watchTicketFragment);
    await page.goto(fixture.origin + '/sign-in');
    await expect(page.getByLabel('Password', { exact: true })).toBeVisible();
    await page.evaluate(() => { document.documentElement.dataset.openSignInTab = 'original'; });
    await page.goto(await fixture.signInLink());
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    await expect(page).toHaveURL(fixture.origin + '/');
    await expect(page.locator('html')).toHaveAttribute('data-hash-at-redeem', '');

    await expect(page.locator('html')).toHaveAttribute('data-open-sign-in-tab', 'original');

    const reused = page.waitForResponse((response) => response.url().endsWith('/v0/sign-in/local-ticket'));
    await page.goto(await fixture.signInLink());
    expect((await reused).status()).toBe(204);
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
  } finally {
    await fixture.close();
  }
});

test('a stalled local redemption expires and shows the ordinary form', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.route(fixture.origin + '/v0/sign-in/local-ticket', () => {});
    await page.goto(await fixture.signInLink());
    await expect(page.getByText(ticketFailure, { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(page.getByLabel('Password', { exact: true })).toBeVisible();
    await expect(page).toHaveURL(fixture.origin + '/sign-in');
  } finally {
    await page.unrouteAll({ behavior: 'ignoreErrors' });
    await fixture.close();
  }
});

/** The address an app opens: a ticket minted with its own secret, leading to one page. */
async function appLink(fixture: RecorderFixture, wanted: string) {
  const { ticket } = (await fixture.api<{ ticket: string }>('POST', '/sign-in/browser-ticket')).value;
  return `${fixture.origin}/sign-in?next=${encodeURIComponent(wanted)}#ticket=${ticket}`;
}

test('a link from an app opens its page, names its device, and asks for a password where it must', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.addInitScript(watchTicketFragment);
    const address = fixture.origin + '/settings/people';
    await page.goto(await appLink(fixture, '/settings/people'));
    await expect(page).toHaveURL(address);
    await expect(page.locator('html')).toHaveAttribute('data-hash-at-redeem', '');
    const devices = page.locator('[data-settings-group="devices"] [data-settings-row^="device-"]');
    await expect(devices.filter({ has: page.locator('[data-this-device]') })).toContainText('Opened from Test setup');

    await page.getByRole('button', { name: 'Sign In a New Device…' }).click();
    const ask = page.locator('[data-settings-dialog="full-sign-in"]');
    await expect(ask).toContainText('To change this, sign in with your password.');
    await ask.getByRole('button', { name: 'Cancel' }).click();
    await expect(ask).toHaveCount(0);
    const pairing = page.locator('[data-settings-dialog="pairing"]');
    await expect(pairing).toContainText('To change this, sign in with your password.');
    await page.keyboard.press('Escape');
    await expect(pairing).toHaveCount(0);
    await page.getByRole('button', { name: 'Sign In a New Device…' }).click();
    await ask.getByRole('button', { name: 'Sign Out and Sign In' }).click();
    await expect(page.getByLabel('Password', { exact: true })).toBeVisible();
    await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fsettings%2Fpeople');
    await context.addCookies([await fixture.sessionCookie()]);
    await page.reload();
    await expect(page).toHaveURL(address);
  } finally {
    await fixture.close();
  }
});

test('a used link from an app still leads to its page through the normal form', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    const link = await appLink(fixture, '/settings/server');
    await page.goto(link);
    await expect(page).toHaveURL(fixture.origin + '/settings/server');
    await context.clearCookies();
    await page.goto(link);
    await expect(page.getByText(ticketFailure, { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Use an invitation code' }).click();
    await page.getByLabel('Invitation code').fill(await fixture.invitation());
    await page.getByRole('button', { name: 'Sign in', exact: true }).click();
    await expect(page).toHaveURL(fixture.origin + '/settings/server');
  } finally {
    await fixture.close();
  }
});

test('a link from an app leaves a browser signed in as someone else alone', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    const other = randomUUID();
    await fixture.api('PUT', `/users/${other}`, { name: 'Sam', role: 'viewer', grants: [] }, { 'If-None-Match': '*' });
    await context.addCookies([await fixture.sessionCookie(other)]);
    const words = 'This browser is signed in as someone else. Sign out first, then open the link again.';
    const who = () => page.evaluate(async () => (await (await fetch('/v0/session')).json()).user_id as string);

    await page.goto(await appLink(fixture, '/settings/people'));
    await expect(page.getByText(words, { exact: true })).toBeVisible();
    expect(await who()).toBe(other);
    await page.getByRole('button', { name: 'Stay signed in' }).click();
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();

    // The same in a tab that is already open and signed in.
    await page.goto(fixture.origin + '/sign-in');
    await expect(page.locator('main[data-screen="grid"]')).toBeVisible();
    await page.evaluate((link) => { location.href = link; }, await appLink(fixture, '/settings/people'));
    await expect(page.getByText(words, { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Sign Out' }).click();
    await expect(page.getByLabel('Password', { exact: true })).toBeVisible();
    await page.goto(await appLink(fixture, '/settings/people'));
    await expect(page).toHaveURL(fixture.origin + '/settings/people');
    expect(await who()).not.toBe(other);
  } finally {
    await fixture.close();
  }
});

test('a link pasted into a sign-in tab says who another tab signed in as', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.goto(fixture.origin + '/settings/people');
    await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fsettings%2Fpeople');
    await page.evaluate(() => { document.documentElement.dataset.openSignInTab = 'original'; });
    // Another tab signs in to another account: this one still shows the form.
    const other = randomUUID();
    await fixture.api('PUT', `/users/${other}`, { name: 'Sam', role: 'viewer', grants: [] }, { 'If-None-Match': '*' });
    await context.addCookies([await fixture.sessionCookie(other)]);
    await expect(page.getByLabel('Password', { exact: true })).toBeVisible();

    // The same address with a ticket: only the fragment changes, so the page isn't loaded again.
    await page.evaluate((link) => { location.href = link; }, await appLink(fixture, '/settings/people'));
    await expect(page.getByText('This browser is signed in as someone else. Sign out first, then open the link again.', { exact: true })).toBeVisible();
    await expect(page).toHaveURL(fixture.origin + '/sign-in?next=%2Fsettings%2Fpeople');
    await expect(page.locator('html')).toHaveAttribute('data-open-sign-in-tab', 'original');
    await page.getByRole('button', { name: 'Stay signed in' }).click();
    await expect(page.locator('main[data-screen="settings"]')).toBeVisible();
    await expect(page.locator('html')).toHaveAttribute('data-open-sign-in-tab', 'original');
  } finally {
    await fixture.close();
  }
});

test('a channel written in a session from an app is kept in its sheet while a password is asked for', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await page.goto(await appLink(fixture, '/settings/notifications'));
    await page.locator('[data-channel-new]').click();
    const sheet = page.locator('[data-settings-dialog="new-channel"]');
    const name = sheet.locator('[data-channel-new-name]');
    await name.fill('Doorbell hook');
    await sheet.getByRole('radio', { name: 'Webhook' }).click();
    await sheet.locator('[data-receiver-url]').fill('https://hook.example.test/fixture');
    await sheet.locator('[data-receiver-secret]').fill('fixture signing secret');
    const save = sheet.locator('[data-receiver-send]');

    const ask = page.locator('[data-settings-dialog="full-sign-in"]');
    for (const close of [() => ask.getByRole('button', { name: 'Cancel' }).click(), () => page.keyboard.press('Escape')]) {
      await save.click();
      await expect(ask).toContainText('To change this, sign in with your password.');
      await close();
      await expect(ask).toHaveCount(0);
      await expect(sheet).toBeVisible();
      await expect(name).toHaveValue('Doorbell hook');
      await expect(sheet.locator('[data-receiver-url]')).toHaveValue('https://hook.example.test/fixture');
      await expect(sheet.locator('[data-receiver-secret]')).toHaveValue('fixture signing secret');
      await expect(save).toBeEnabled();
    }
    expect((await fixture.api<{ items: unknown[] }>('GET', '/notification-channels')).value.items).toHaveLength(0);
  } finally {
    await fixture.close();
  }
});
