import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { createServer, type Server } from 'node:http';
import type { Info, Item_for_NotificationChannel, Item_for_NotificationRule, NotificationDelivery, NotificationRule, Weekday } from '../../src/lib/sw/api';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Settings → Notifications, in Chrome and WebKit,
// against the fixture server: rules and channels are the server's own (made through its API), while recent deliveries,
// most test sends and one 412 are answered by the test. Resend uses a loopback receiver, and SMTP is configured with a loopback address. The other local receivers use port 9, and every context goes through useLoopbackApp before its first page.
// Nothing here saves or opens a picture of a camera.

type TestWindow = Window & { __cspViolations?: string[] };

const settingsPage = (page: Page) => page.locator('[data-settings-page="notifications"]');
const sidebarLink = (page: Page) => page.locator('nav[data-settings-nav] a[data-settings-link="notifications"]');
const ruleRow = (page: Page, id: string) => page.locator(`[data-rule="${id}"]`);
const channelRow = (page: Page, id: string) => page.locator(`[data-channel="${id}"]`);
const sheet = (page: Page, name: string) => page.locator(`[data-settings-dialog="${name}"]`);

/** Collects content-policy violations, page errors and console errors; `check` expects none. */
async function watch(page: Page) {
  await page.addInitScript(() => {
    const violations: string[] = [];
    (window as TestWindow).__cspViolations = violations;
    document.addEventListener('securitypolicyviolation', (event) => violations.push(`${event.violatedDirective}: ${event.blockedURI}`));
  });
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => { if (message.type() === 'error' && !/Failed to load resource/.test(message.text())) errors.push(`console: ${message.text()}`); });
  return async (where: string) => {
    expect(await page.evaluate(() => (window as TestWindow).__cspViolations ?? []), where).toEqual([]);
    expect(errors, where).toEqual([]);
  };
}

const delivery = (sequence: number, channel: string, rule: string, state: NotificationDelivery['state'], extra: Partial<NotificationDelivery> = {}): NotificationDelivery => ({
  sequence, rule_id: rule, channel_id: channel, incident_id: randomUUID(), phase: 'start', created_us: Date.now() * 1000 - sequence * 60_000_000,
  state, attempts: 1, next_attempt_us: null, finished_us: null, status: state === 'delivered' ? 200 : null, error: null, picture: 'none', ...extra,
});

test.describe('settings notifications', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let mail: Server;
  const sentMail: { path: string | undefined; authorization: string | undefined; body: unknown }[] = [];
  let admin: Cookie;
  let zone: string;
  const phone = randomUUID();
  const hook = randomUUID();
  const night = randomUUID();
  const custom = randomUUID();

  async function put<T>(path: string, body: unknown) {
    return (await fixture.api<T>('PUT', path, body, { 'If-None-Match': '*' })).value;
  }
  const rule = async (id: string) => (await fixture.api<Item_for_NotificationRule>('GET', `/notification-rules/${id}`)).value;
  const channel = async (id: string) => (await fixture.api<Item_for_NotificationChannel>('GET', `/notification-channels/${id}`)).value;

  /** A temporary rule whose sheet is open with a name typed while another device renamed it: Save shows the review. */
  async function ruleReview(page: Page) {
    const id = randomUUID();
    await put(`/notification-rules/${id}`, { name: 'Under review', enabled: false, channel_ids: [hook], cameras: [], classes: [], zones: [], kinds: ['motion'], schedule: null, cooldown_us: 0 });
    await expect(ruleRow(page, id)).toBeVisible();
    await ruleRow(page, id).locator('[data-rule-open]').click();
    const rules = sheet(page, 'rule');
    await rules.locator('[data-rule-name]').fill('Mine');
    await fixture.api('PUT', `/notification-rules/${id}`, { name: 'Theirs', enabled: false, channel_ids: [hook], cameras: [], classes: [], zones: [], kinds: ['object'], schedule: null, cooldown_us: 0 }, { 'If-Match': '"1"' });
    await rules.locator('[data-rule-save]').click();
    await expect(rules.locator('[data-rule-review]')).toBeVisible();
    return { rules, id, done: async () => {
      await rules.locator('[data-rule-cancel]').click();
      const discard = rules.locator('[data-discard]');
      if (await discard.count()) await discard.click();
      await expect(rules).toHaveCount(0);
      await fixture.api('DELETE', `/notification-rules/${id}`, undefined, { 'If-Match': '"2"' });
    } };
  }

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    mail = createServer(async (request, response) => {
      let text = '';
      for await (const chunk of request.setEncoding('utf8')) text += chunk;
      sentMail.push({ path: request.url, authorization: request.headers.authorization, body: JSON.parse(text) });
      response.writeHead(200).end('{}');
    }).listen(0, '127.0.0.1');
    await once(mail, 'listening');
    const address = mail.address();
    if (!address || typeof address === 'string') throw new Error('No loopback port assigned');
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, {
      serverEnv: { SW_TEST_EMAIL_API: `http://127.0.0.1:${address.port}` },
    });
    admin = await fixture.sessionCookie();
    zone = (await fixture.api<Info>('GET', '/info')).value.timezone;
    await put(`/notification-channels/${phone}`, { name: 'Phone', type: 'ntfy', settings: { server: 'http://127.0.0.1:9/', topic: 'fixture_topic', token: 'fixture-token' } });
    await put(`/notification-channels/${hook}`, {
      name: 'Home Assistant', type: 'webhook',
      settings: { url: 'http://127.0.0.1:9/hook', headers: [{ name: 'Authorization', value: 'Bearer fixture' }], signing_secret: 'fixture-secret' },
    });
    const every: Weekday[] = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];
    const next = (day: Weekday) => every[(every.indexOf(day) + 1) % 7];
    await put(`/notification-rules/${night}`, {
      name: 'Person at night', enabled: true, channel_ids: [phone], cameras: fixture.cameras.map((camera) => camera.id), classes: [1], zones: [], kinds: [],
      schedule: { zone, intervals: every.flatMap((day) => [{ day, start_minute: 1320, end_minute: 1440 }, { day: next(day), start_minute: 0, end_minute: 360 }]) },
      cooldown_us: 0,
    } satisfies NotificationRule);
    // What the sheet can't express: a species, both kinds with a class, another time zone, two intervals on a day, 7 minutes.
    await put(`/notification-rules/${custom}`, {
      name: 'Bears', enabled: false, channel_ids: [hook], cameras: [], classes: [1, 301], zones: [], kinds: ['object', 'motion'],
      schedule: { zone: zone === 'Europe/London' ? 'America/Boise' : 'Europe/London', intervals: [{ day: 'mon', start_minute: 1260, end_minute: 1440 }, { day: 'mon', start_minute: 0, end_minute: 360 }] },
      cooldown_us: 420_000_000,
    } satisfies NotificationRule);
  });

  test.afterAll(async () => {
    try {
      await fixture?.close();
    } finally {
      if (mail) await new Promise<void>((resolve, reject) => mail.close((error) => error ? reject(error) : resolve()));
    }
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
    // Recent deliveries: Home Assistant's latest is waiting to be tried again after it couldn't connect; Phone's arrived.
    // A channel's own (?channel_id=) are its share of them, as the server would list them.
    await page.route(`${fixture.origin}/v0/notification-deliveries**`, (route) => {
      const items = [
        delivery(9, hook, custom, 'pending', { attempts: 3, error: 'connect', next_attempt_us: Date.now() * 1000 + 40_000_000 }),
        delivery(8, phone, night, 'delivered', { picture: 'sent' }),
        delivery(7, hook, custom, 'failed', { attempts: 6, error: 'expired' }),
      ];
      const only = new URL(route.request().url()).searchParams.get('channel_id');
      return route.fulfill({ json: { items: only ? items.filter((item) => item.channel_id === only) : items } });
    });
  }

  test('Apple devices can be the only receiver, and one switch asks for the end everywhere', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await page.locator('[data-rule-new]').click();
    const rules = sheet(page, 'rule');
    await rules.locator('[data-rule-name]').fill('Apple alerts');
    const apple = rules.locator('[data-pick="apple-devices"]');
    await apple.getByRole('button', { name: /^Apple devices: / }).click();
    const account = apple.getByRole('checkbox').first();
    await expect(account).toBeVisible();
    const accountName = (await apple.locator('label').first().innerText()).trim();
    await account.check();
    const places = rules.locator('[data-pick="channels"]');
    await places.getByRole('button', { name: /^To: / }).click();
    await places.getByRole('checkbox', { name: 'Home Assistant' }).uncheck();
    const ends = rules.getByRole('switch', { name: 'Also notify when the event ends' });
    await expect(ends).toHaveCount(1);
    await expect(ends).not.toBeChecked();
    await ends.check();
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    const made = page.locator('[data-rule]', { hasText: 'Apple alerts' });
    await expect(made.locator('[data-rule-line]')).toContainText(`Apple devices for ${accountName}, at the start and end`);
    const id = (await made.getAttribute('data-rule'))!;
    const item = await rule(id);
    expect(item.value.channel_ids).toEqual([]);
    expect(item.value.send_end).toBe(true);
    expect(item.value.apple_devices).toMatchObject({ send_end: true });
    expect(item.value.apple_devices?.account_ids).toHaveLength(1);
    // Off writes both off.
    await made.locator('[data-rule-open]').click();
    await expect(ends).toBeChecked();
    await ends.uncheck();
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    await expect(made.locator('[data-rule-line]')).not.toContainText('start and end');
    expect((await rule(id)).value).toMatchObject({ send_end: false, apple_devices: { send_end: false } });
    await fixture.api('DELETE', `/notification-rules/${id}`, undefined, { 'If-Match': `"${(await rule(id)).version}"` });
  });

  test('the end switch is off for a new channel rule, and Apple accounts added later take its value', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await page.locator('[data-rule-new]').click();
    const rules = sheet(page, 'rule');
    const ends = rules.getByRole('switch', { name: 'Also notify when the event ends' });
    await expect(ends).not.toBeChecked();
    await rules.locator('[data-rule-name]').fill('Both ends');
    await ends.check();
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    const made = page.locator('[data-rule]', { hasText: 'Both ends' });
    await expect(made.locator('[data-rule-line]')).toContainText('at the start and end');
    const id = (await made.getAttribute('data-rule'))!;
    let item = await rule(id);
    expect(item.value.send_end).toBe(true);
    expect(item.value.apple_devices ?? null).toBeNull();

    await made.locator('[data-rule-open]').click();
    const apple = rules.locator('[data-pick="apple-devices"]');
    await apple.getByRole('button', { name: /^Apple devices: / }).click();
    await apple.getByRole('checkbox').first().check();
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    item = await rule(id);
    expect(item.value).toMatchObject({ send_end: true, apple_devices: { send_end: true } });

    // On for the Apple devices alone reads as on; taking their accounts away never turns the channels' end on.
    await fixture.api('PUT', `/notification-rules/${id}`, { ...item.value, send_end: false }, { 'If-Match': `"${item.version}"` });
    await expect(made.locator('[data-rule-line]')).toContainText('(start and end)');
    await made.locator('[data-rule-open]').click();
    await expect(ends).toBeChecked();
    await apple.getByRole('button', { name: /^Apple devices: / }).click();
    await apple.getByRole('checkbox').first().uncheck();
    await expect(ends).not.toBeChecked();
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    item = await rule(id);
    expect(item.value).toMatchObject({ send_end: false, apple_devices: { account_ids: [], send_end: false } });
    await fixture.api('DELETE', `/notification-rules/${id}`, undefined, { 'If-Match': `"${item.version}"` });
  });

  test('a rule saves two places and shows both when reopened', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await page.locator('[data-rule-new]').click();
    const rules = sheet(page, 'rule');
    const places = rules.locator('[data-pick="channels"]');
    await rules.locator('[data-rule-name]').fill('Two places');
    await expect(places).toBeVisible();
    await places.getByRole('button', { name: /^To: / }).click();
    await places.getByRole('checkbox', { name: 'Home Assistant' }).uncheck();
    await expect(rules.locator('[data-rule-save]')).toBeDisabled();
    await places.getByRole('checkbox', { name: 'Home Assistant' }).check();
    await places.getByRole('checkbox', { name: 'Phone' }).check();
    await expect(places).toContainText('Each event goes to every place chosen.');
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);

    const row = page.locator('[data-rule]', { hasText: 'Two places' });
    await expect(row.locator('[data-rule-line]')).toContainText('to Home Assistant, Phone');
    const id = (await row.getAttribute('data-rule'))!;
    try {
      expect((await rule(id)).value).toMatchObject({ channel_ids: [hook, phone] });
      await row.locator('[data-rule-open]').click();
      await places.getByRole('button', { name: 'To: Home Assistant, Phone' }).click();
      await expect(places.getByRole('checkbox', { name: 'Home Assistant' })).toBeChecked();
      await expect(places.getByRole('checkbox', { name: 'Phone' })).toBeChecked();
      await rules.locator('[data-rule-cancel]').click();
      await expect(rules).toHaveCount(0);
    } finally {
      await fixture.api('DELETE', `/notification-rules/${id}`, undefined, { 'If-Match': '"1"' });
    }
  });

  test('email is first and both ways can be saved and tested', async ({ context, page }) => {
    await open(context, page);
    await page.goto(fixture.origin + '/settings/notifications');
    const adding = sheet(page, 'new-channel');
    const saved: unknown[] = [];
    await page.route(fixture.origin + '/v0/notification-channels/*', (route) => {
      if (route.request().method() === 'PUT') saved.push(route.request().postDataJSON());
      return route.fallback();
    });
    await page.route(fixture.origin + '/v0/notification-channels/*/test', (route) =>
      route.fulfill({ json: { delivered: true, status: 250, error: null } }));

    await page.locator('[data-channel-new]').click();
    const kinds = adding.locator('[data-receiver-kind]');
    for (const [index, name] of ['Email', 'Pushover', 'ntfy', 'Webhook', 'MQTT'].entries()) {
      await expect(kinds.getByRole('radio').nth(index)).toHaveAccessibleName(name);
    }
    await adding.getByRole('radio', { name: 'Email' }).click();
    await expect(adding.getByLabel('Provider').locator('option')).toHaveText(['Gmail', 'iCloud', 'Fastmail', 'Other']);
    const passwordHelp = adding.getByRole('link', { name: 'Create an app password' });
    await expect(passwordHelp).toHaveAttribute('href', /support\.google\.com/);
    await adding.getByLabel('Provider').selectOption({ label: 'iCloud' });
    await expect(passwordHelp).toHaveAttribute('href', /support\.apple\.com/);
    await adding.getByLabel('Provider').selectOption({ label: 'Fastmail' });
    await expect(passwordHelp).toHaveAttribute('href', /fastmail\.com/);
    await adding.getByLabel('Provider').selectOption({ label: 'Other' });
    await adding.getByLabel('Host').fill('127.0.0.1');
    await adding.getByLabel('Port').fill('465');
    await adding.getByLabel('Account address').fill('sender@example.invalid');
    await adding.getByLabel('App password').fill('fixture-app-password');
    await expect(adding.getByLabel('App password')).toHaveAttribute('type', 'password');
    await adding.locator('[data-channel-new-name]').fill('Fixture SMTP');
    await adding.locator('[data-receiver-send]').click();
    await expect(adding).toHaveCount(0);
    expect(saved[0]).toMatchObject({ type: 'email', settings: { email: {
      method: 'smtp', host: '127.0.0.1', port: 465, security: 'tls',
      account: 'sender@example.invalid', app_password: 'fixture-app-password',
    } } });

    expect(saved[0]).not.toHaveProperty('settings.email.to');
    const smtp = page.locator('[data-channel]', { hasText: 'Fixture SMTP' });
    await smtp.locator('[data-channel-open]').click();
    const overview = sheet(page, 'channel');
    await expect(overview.locator('.nf-row', { has: page.getByText('To', { exact: true }) })).toContainText('sender@example.invalid');
    await overview.getByRole('button', { name: 'Edit…', exact: true }).click();
    const editor = sheet(page, 'receiver');
    await expect(editor.getByLabel('To address')).toHaveValue('');
    await expect(editor.getByLabel('To address')).toHaveAttribute('placeholder', 'sender@example.invalid');
    const password = editor.getByLabel('App password');
    await expect(password).toHaveAttribute('placeholder', 'Saved; leave empty to keep');
    await editor.getByLabel('Host').fill('127.0.0.2');
    await expect(password).toHaveAttribute('placeholder', 'Re-enter the app password');
    await editor.locator('[data-receiver-send]').click();
    await expect(editor.locator('[data-receiver-problem]')).toHaveText('Enter the app password.');
    expect(saved).toHaveLength(1);
    await editor.getByRole('button', { name: 'Cancel', exact: true }).click();

    await page.locator('[data-channel-new]').click();
    await adding.getByRole('radio', { name: 'Email' }).click();
    await adding.getByLabel('Send using').selectOption({ label: 'A sending service' });
    const service = adding.getByLabel('Service', { exact: true });
    await expect(service.locator('option')).toHaveText(['Resend', 'Postmark', 'Mailgun']);
    await expect(service).toHaveValue('resend');
    await service.selectOption({ label: 'Mailgun' });
    await adding.getByLabel('Sending domain').fill('mg.example.invalid');
    await adding.getByLabel('Region').selectOption({ label: 'EU' });
    await adding.getByLabel('API key').fill('fixture-api-key');
    await expect(adding.getByLabel('API key')).toHaveAttribute('type', 'password');
    await adding.getByLabel('From address').fill('sender@example.invalid');
    await adding.getByLabel('To address').fill('owner@example.invalid');
    await adding.locator('[data-channel-new-name]').fill('Fixture service');
    await adding.locator('[data-receiver-send]').click();
    await expect(adding).toHaveCount(0);
    expect(saved[1]).toMatchObject({ type: 'email', settings: { email: {
      method: 'mailgun', region: 'eu', domain: 'mg.example.invalid', api_key: 'fixture-api-key',
      from: 'sender@example.invalid', to: 'owner@example.invalid',
    } } });

    for (const name of ['Fixture SMTP', 'Fixture service']) {
      const row = page.locator('[data-channel]', { hasText: name });
      const id = (await row.getAttribute('data-channel'))!;
      const stored = await channel(id);
      expect(stored.value).toMatchObject({ name, type: 'email', email: { credential_set: true } });
      expect(stored.value.email).not.toHaveProperty('app_password');
      expect(stored.value.email).not.toHaveProperty('api_key');
      await row.locator('[data-channel-test]').click();
      await expect(row.locator('[data-test-line]')).toHaveText('Test sent. The receiver answered 250.');
      await fixture.api('DELETE', '/notification-channels/' + id, undefined, { 'If-Match': '"' + stored.version + '"' });
      await expect(row).toHaveCount(0);
    }
  });

  test('edits a Resend sender and tests it with the saved key', async ({ context, page }) => {
    await open(context, page);
    await page.goto(fixture.origin + '/settings/notifications');
    await page.locator('[data-channel-new]').click();
    const adding = sheet(page, 'new-channel');
    await adding.getByRole('radio', { name: 'Email' }).click();
    await adding.getByLabel('Send using').selectOption('service');
    await adding.getByLabel('API key').fill('fixture-edit-key');
    await adding.getByLabel('From address').fill('old@example.invalid');
    await adding.getByLabel('To address').fill('owner@example.invalid');
    await adding.locator('[data-channel-new-name]').fill('Edit Resend');
    await adding.locator('[data-receiver-send]').click();
    await expect(adding).toHaveCount(0);
    const row = page.locator('[data-channel]', { hasText: 'Edit Resend' });
    const id = (await row.getAttribute('data-channel'))!;
    try {
      await row.locator('[data-channel-open]').click();
      const overview = sheet(page, 'channel');
      await expect(overview).toContainText('old@example.invalid');
      await expect(overview).toContainText('owner@example.invalid');
      await overview.getByRole('button', { name: 'Edit…', exact: true }).click();
      const editor = sheet(page, 'receiver');
      await expect(editor.getByLabel('From address')).toHaveValue('old@example.invalid');
      await expect(editor.getByLabel('To address')).toHaveValue('owner@example.invalid');
      await expect(editor.getByLabel('API key')).toHaveValue('');
      await expect(editor.getByLabel('API key')).toHaveAttribute('placeholder', 'Saved; leave empty to keep');
      await editor.getByLabel('From address').fill('updated@example.invalid');
      await editor.getByRole('button', { name: 'Save', exact: true }).click();
      await expect(editor).toHaveCount(0);
      await row.locator('[data-channel-test]').click();
      await expect(row.locator('[data-test-line]')).toHaveText('Test sent. The receiver answered 200.');
      expect(sentMail).toEqual([{
        path: '/emails', authorization: 'Bearer fixture-edit-key',
        body: expect.objectContaining({ from: 'updated@example.invalid', to: ['owner@example.invalid'] }),
      }]);
    } finally {
      const current = await channel(id);
      await fixture.api('DELETE', '/notification-channels/' + id, undefined, { 'If-Match': '"' + current.version + '"' });
    }
  });

  test('rules with their lines, channels with Working or Failing and Send Test, recent deliveries, and the amber dot', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await expect(page.getByRole('heading', { level: 1, name: 'Notifications' })).toBeVisible();
    await expect(settingsPage(page).locator('[data-coming-later]')).toHaveCount(0);

    // Each rule's line is built from what it really matches.
    const names = fixture.cameras.map((camera) => camera.name).join(', ');
    await expect(ruleRow(page, night).locator('[data-rule-line]')).toHaveText(`People · ${names} · 22:00 – 06:00 · to Phone`);
    // Both kinds with a class filter matches only those object events, since motion has no classes.
    await expect(ruleRow(page, custom).locator('[data-rule-line]')).toHaveText(/^People, [^·]+ · every camera · custom times, set through the API \(.+\) · to Home Assistant, at most once every 7 minutes$/);
    await expect(ruleRow(page, custom).locator('[data-rule-switch]')).not.toBeChecked();

    // Working or Failing from each channel's latest delivery; a failing one says why and puts the amber dot on the sidebar.
    await expect(channelRow(page, phone)).toHaveAttribute('data-channel-status', 'working');
    await expect(channelRow(page, phone)).toContainText('ntfy · token set');
    await expect(channelRow(page, hook)).toHaveAttribute('data-channel-status', 'failing');
    await expect(channelRow(page, hook)).toContainText('Webhook · Authorization header · signing secret set');
    await expect(channelRow(page, hook)).toContainText('Couldn’t connect. Each notification is tried up to six times within an hour.');
    await expect(sidebarLink(page).locator('[data-attention-dot="amber"]')).toBeVisible();
    await expect(sidebarLink(page).locator('[data-attention-count]')).toHaveCount(0);

    // Recent: the newest first, with their state.
    await expect(page.locator('[data-delivery] [data-delivery-state]')).toHaveText(['Trying again', 'Delivered', 'Failed after 6 attempts']);

    // Send Test: one request with an Idempotency-Key, and the outcome under the row. The test answers it.
    const keys: string[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${phone}/test`, (route) => {
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      return route.fulfill({ json: { delivered: true, status: 200, error: null } });
    });
    await channelRow(page, phone).locator('[data-channel-test]').click();
    await expect(channelRow(page, phone).locator('[data-test-line]')).toHaveText('Test sent. The receiver answered 200.');
    expect(keys).toHaveLength(1);
    expect(keys[0]).toMatch(/^[0-9a-f-]{36}$/);
    // A test that is still sending on the server keeps its key: Check Again, the row's only action, asks with the same one.
    await page.unroute(`${fixture.origin}/v0/notification-channels/${phone}/test`);
    const again: string[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${hook}/test`, (route) => {
      again.push(route.request().headers()['idempotency-key'] ?? '');
      return again.length < 3
        ? route.fulfill(again.length === 1 ? { status: 502, body: '' } : { status: 409, json: { code: 'conflict', message: 'The first request is still running.' } })
        : route.fulfill({ json: { delivered: false, status: 401, error: 'auth' } });
    });
    await channelRow(page, hook).locator('[data-channel-test]').click();
    await expect(channelRow(page, hook).locator('[data-test-line]')).toContainText('The server is still doing this.');
    await expect(channelRow(page, hook).locator('[data-channel-test]')).toHaveCount(0);
    await channelRow(page, hook).locator('[data-channel-check]').click();
    await expect(channelRow(page, hook).locator('[data-test-line]')).toHaveText('The test didn’t arrive. The receiver refused the sign-in (401).');
    expect(new Set(again).size).toBe(1);
    await expect(channelRow(page, hook).locator('[data-channel-test]')).toBeVisible();

    // A dropped reply, then a 409 on the repeat: Send Test stays unavailable, and another test is sent only once it is
    // confirmed, with a key of its own.
    const lost: string[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${phone}/test`, (route) => {
      lost.push(route.request().headers()['idempotency-key'] ?? '');
      if (lost.length === 1) return route.abort();
      if (lost.length === 2) return route.fulfill({ status: 409, json: { code: 'conflict', message: 'The first request is still running.' } });
      return route.fulfill({ json: { delivered: true, status: 200, error: null } });
    });
    await channelRow(page, phone).locator('[data-channel-test]').click();
    await expect(channelRow(page, phone).locator('[data-test-line]')).toContainText('The server is still doing this.');
    expect(lost).toHaveLength(2);
    expect(lost[1]).toBe(lost[0]);
    await expect(channelRow(page, phone).locator('[data-channel-test]')).toHaveCount(0);
    await expect(channelRow(page, phone).locator('[data-channel-check]')).toBeVisible();
    await channelRow(page, phone).locator('[data-channel-test-another]').click();
    const another = sheet(page, 'send-another');
    await expect(another).toContainText('The first test’s outcome isn’t known yet');
    await another.getByRole('button', { name: 'Cancel' }).click();
    await expect(another).toHaveCount(0);
    expect(lost).toHaveLength(2);
    await channelRow(page, phone).locator('[data-channel-test-another]').click();
    await another.locator('[data-confirm]').click();
    await expect(channelRow(page, phone).locator('[data-test-line]')).toHaveText('Test sent. The receiver answered 200.');
    expect(lost).toHaveLength(3);
    expect(lost[2]).not.toBe(lost[0]);
    await page.unroute(`${fixture.origin}/v0/notification-channels/${phone}/test`);

    // The switch saves at once.
    await ruleRow(page, night).locator('[data-rule-switch]').uncheck();
    await expect.poll(async () => (await rule(night)).value.enabled).toBe(false);
    await ruleRow(page, night).locator('[data-rule-switch]').check();
    await expect.poll(async () => (await rule(night)).value.enabled).toBe(true);

    // Search finds Send to by "ntfy" and opens the page at it.
    await page.goto(`${fixture.origin}/settings/cameras`);
    await page.getByRole('searchbox', { name: 'Search settings' }).fill('ntfy');
    await page.locator('[data-search-hit]').first().click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/notifications`);
    await expect(page.locator('[data-settings-row="send-to"]')).toBeFocused();
    await check('notifications page');
  });

  test('the rule sheet: a round trip, each custom part kept exactly, a new rule, and Delete Rule', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);

    // The sheet reads the rule as its own choices.
    await ruleRow(page, night).locator('[data-rule-open]').click();
    const rules = sheet(page, 'rule');
    await expect(rules.locator('[data-rule-name]')).toHaveValue('Person at night');
    await expect(rules.locator('[data-rule-events]').getByRole('radio', { name: 'People, vehicles or animals' })).toBeChecked();
    await expect(rules.locator('[data-class="1"]')).toHaveAttribute('aria-pressed', 'true');
    await expect(rules.getByRole('switch', { name: 'Also when home' })).toBeChecked();
    await expect(rules.getByRole('switch', { name: 'Only at certain times' })).toBeChecked();
    await expect(rules.locator('[data-day][aria-pressed="true"]')).toHaveCount(7);
    await expect(rules.locator('[data-time="from"]')).toHaveValue('22:00');
    await expect(rules.locator('[data-time="to"]')).toHaveValue('06:00');
    await expect(rules.locator('[data-rule-zone]')).toContainText(`Times are the server’s: ${zone}.`);
    // Change it: the name, Vehicles too, not on Sunday, at most once every 5 minutes.
    await rules.locator('[data-rule-name]').fill('People and vehicles at night');
    await rules.locator('[data-class="2"]').click();
    await rules.locator('[data-day="sun"]').click();
    await rules.locator('[data-rule-cooldown]').selectOption({ label: '5 minutes' });
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    const saved = (await rule(night)).value;
    expect(saved).toMatchObject({ name: 'People and vehicles at night', classes: [1, 2], cooldown_us: 300_000_000 });
    const intervals = saved.schedule!.intervals.map((each) => `${each.day} ${each.start_minute}-${each.end_minute}`).sort();
    // Mon–Sat 22:00–24:00, and Tue–Sun 00:00–06:00: Sunday night's run into Monday is gone.
    expect(intervals).toEqual(['fri 0-360', 'fri 1320-1440', 'mon 1320-1440', 'sat 0-360', 'sat 1320-1440', 'sun 0-360', 'thu 0-360', 'thu 1320-1440', 'tue 0-360', 'tue 1320-1440', 'wed 0-360', 'wed 1320-1440']);
    await expect(ruleRow(page, night).locator('[data-rule-line]')).toContainText('People, vehicles · ');
    await expect(ruleRow(page, night).locator('[data-rule-line]')).toContainText('Mon–Sat 22:00 – 06:00 · to Phone, at most once every 5 minutes');

    // Each custom part is shown read-only with Replace…, and kept exactly when the rest is saved.
    const before = (await rule(custom)).value;
    await ruleRow(page, custom).locator('[data-rule-open]').click();
    await expect(rules.locator('[data-custom="events"]')).toContainText(/^People, /);
    await expect(rules.locator('[data-custom="events"]')).not.toContainText('plain motion');
    // A custom schedule shows its own intervals.
    await expect(rules.locator('[data-custom="schedule"]')).toContainText('Mon 00:00 – 06:00, Mon 21:00 – 00:00');
    await expect(rules.locator('[data-custom="cooldown"]')).toHaveText('7 minutes (custom)');
    await expect(rules.locator('[data-replace]')).toHaveCount(3);
    await rules.locator('[data-rule-name]').fill('Bears and people');
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    const after = (await rule(custom)).value;
    expect(after).toEqual({ ...before, name: 'Bears and people' });
    expect(JSON.stringify(after.schedule)).toBe(JSON.stringify(before.schedule));

    // Replace… writes the sheet's own value instead: the cooldown becomes 5 minutes, the rest still kept.
    await ruleRow(page, custom).locator('[data-rule-open]').click();
    await rules.locator('[data-replace="cooldown"]').click();
    await expect(rules.locator('[data-rule-cooldown]')).toHaveValue('300000000');
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    expect((await rule(custom)).value).toEqual({ ...before, name: 'Bears and people', cooldown_us: 300_000_000 });

    // A new rule: Plain motion, any time, to Home Assistant.
    await page.locator('[data-rule-new]').click();
    await expect(rules.getByRole('heading', { name: 'New Rule' })).toBeVisible();
    await rules.locator('[data-rule-name]').fill('Motion at the gate');
    await rules.getByRole('radio', { name: 'Plain motion' }).click();
    const places = rules.locator('[data-pick="channels"]');
    await places.getByRole('button', { name: /^To: / }).click();
    await places.getByRole('checkbox', { name: 'Home Assistant' }).check();
    await places.getByRole('checkbox', { name: 'Phone' }).uncheck();
    await rules.locator('[data-rule-save]').click();
    await expect(rules).toHaveCount(0);
    const made = page.locator('[data-rule]', { hasText: 'Motion at the gate' });
    await expect(made.locator('[data-rule-line]')).toHaveText('Plain motion · every camera · to Home Assistant');
    const id = await made.getAttribute('data-rule');
    expect((await rule(id!)).value).toMatchObject({ kinds: ['motion'], classes: [], cameras: [], schedule: null, modes: ['away'], channel_ids: [hook], enabled: true });

    // Cancel with something typed asks first.
    await made.locator('[data-rule-open]').click();
    await rules.locator('[data-rule-name]').fill('Something else');
    await rules.locator('[data-rule-cancel]').click();
    await expect(rules.locator('[data-rule-leaving]')).toBeVisible();
    await rules.locator('[data-discard]').click();
    await expect(rules).toHaveCount(0);

    // Delete Rule…, confirmed.
    await made.locator('[data-rule-open]').click();
    await rules.locator('[data-rule-delete]').click();
    const confirm = sheet(page, 'delete-rule');
    await expect(confirm.getByRole('heading', { name: 'Delete “Motion at the gate”?' })).toBeVisible();
    await confirm.locator('[data-confirm]').click();
    await expect(made).toHaveCount(0);
    await expect.poll(async () => (await fixture.api<{ items: unknown[] }>('GET', '/notification-rules')).value.items.length).toBe(2);
    await check('rule sheet');
  });

  test('the left and removed objects switch is gated on incidents.left_objects', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const id = randomUUID();
    await put(`/notification-rules/${id}`, {
      name: 'Parcel watch', enabled: false, channel_ids: [hook], cameras: [], classes: [], zones: [], kinds: ['object'],
      left_objects: true, schedule: null, cooldown_us: 0,
    } satisfies NotificationRule);
    try {
      // Without incidents.left_objects (fixture server has analysis off), the switch is hidden and saving another field keeps left_objects true.
      await page.goto(`${fixture.origin}/settings/notifications`);
      await expect(ruleRow(page, id)).toBeVisible();
      await ruleRow(page, id).locator('[data-rule-open]').click();
      const rules = sheet(page, 'rule');
      await expect(rules.locator('[data-rule-left-objects]')).toHaveCount(0);
      await rules.locator('[data-rule-name]').fill('Parcel watch renamed');
      await rules.locator('[data-rule-save]').click();
      await expect(rules).toHaveCount(0);
      await expect.poll(async () => (await rule(id)).value).toMatchObject({ name: 'Parcel watch renamed', left_objects: true });

      // With incidents.left_objects advertised, the switch is shown and toggles left_objects off and back on.
      await page.route(`${fixture.origin}/v0/info`, async (route) => {
        const response = await route.fetch();
        const info = (await response.json()) as Info;
        const capabilities = info.capabilities.includes('incidents.left_objects')
          ? info.capabilities
          : [...info.capabilities, 'incidents.left_objects'];
        await route.fulfill({ response, json: { ...info, capabilities } });
      });
      await page.goto(`${fixture.origin}/settings/notifications`);
      await expect(ruleRow(page, id)).toBeVisible();
      await expect(ruleRow(page, id).locator('[data-rule-line]')).toContainText('left and removed objects');
      await ruleRow(page, id).locator('[data-rule-open]').click();
      const toggle = rules.locator('[data-rule-left-objects]');
      await expect(toggle).toBeVisible();
      await expect(toggle).toBeChecked();
      await toggle.uncheck();
      await rules.locator('[data-rule-save]').click();
      await expect(rules).toHaveCount(0);
      await expect.poll(async () => (await rule(id)).value.left_objects).toBe(false);
      await expect(ruleRow(page, id).locator('[data-rule-line]')).not.toContainText('left and removed objects');
      await check('left objects switch');
    } finally {
      const current = await fixture.api<Item_for_NotificationRule>('GET', `/notification-rules/${id}`).catch(() => null);
      if (current) await fixture.api('DELETE', `/notification-rules/${id}`, undefined, { 'If-Match': `"${current.value.version}"` });
    }
  });

  test('a channel: Rename, a 412 on Replace Receiver shows the review and sends nothing, Replace Receiver, Add, and Delete in use', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);

    // Rename changes only the name.
    await channelRow(page, hook).locator('[data-channel-open]').click();
    const channels = sheet(page, 'channel');
    await expect(channels.locator('[data-channel-headers]')).toHaveText('Authorization');
    await expect(channels.locator('[data-channel-secret]')).toHaveText('Set');
    await channels.locator('[data-channel-name]').fill('House');
    await channels.locator('[data-channel-rename]').click();
    await expect(channels).toHaveCount(0);
    await expect.poll(async () => (await channel(hook)).value).toEqual({ name: 'House', type: 'webhook', header_names: ['Authorization'], signing_secret_set: true, token_set: false });
    // The page's own copy hears of it over the event socket.
    await expect(channelRow(page, hook)).toContainText('House');

    // Replace Receiver: the old receiver isn't shown, and the sheet says what is cleared.
    await channelRow(page, hook).locator('[data-channel-open]').click();
    await channels.locator('[data-replace-receiver]').click();
    const receiver = sheet(page, 'receiver');
    await expect(receiver.locator('[data-receiver-url]')).toHaveValue('');
    await expect(receiver.locator('[data-header-name="0"]')).toHaveValue('Authorization');
    await expect(receiver.locator('[data-header-value="0"]')).toHaveValue('');
    await expect(receiver.locator('[data-receiver-warning]')).toHaveText('The Authorization header and the signing secret are set now. Left empty, they’re cleared. Notifications still waiting for the old receiver are cancelled.');
    await receiver.locator('[data-receiver-url]').fill('http://127.0.0.1:9/new-hook');
    await receiver.locator('[data-header-value="0"]').fill('Bearer replaced');

    // The server answers 412: the review shows, and nothing is sent again by itself.
    const puts: string[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${hook}`, (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      puts.push(route.request().postData() ?? '');
      return route.fulfill({ status: 412, json: { code: 'stale_version', message: 'The item changed.', current_version: 99 } });
    });
    await receiver.locator('[data-receiver-send]').click();
    await expect(receiver.locator('[data-receiver-review]')).toContainText('This channel was changed on another device. Its receiver may have been replaced too. Check it before replacing it again.');
    await page.waitForTimeout(1_500);
    expect(puts).toHaveLength(1);
    expect(JSON.parse(puts[0])).toEqual({ name: 'House', type: 'webhook', settings: { url: 'http://127.0.0.1:9/new-hook', headers: [{ name: 'Authorization', value: 'Bearer replaced' }] } });
    // Secrets never reach the address.
    expect(page.url()).not.toContain('replaced');
    await page.unroute(`${fixture.origin}/v0/notification-channels/${hook}`);

    // Replacing it anyway, now against the channel as it is: the signing secret is cleared.
    await receiver.locator('[data-receiver-send]').click();
    await expect(receiver).toHaveCount(0);
    await expect.poll(async () => (await channel(hook)).value).toEqual({ name: 'House', type: 'webhook', header_names: ['Authorization'], signing_secret_set: false, token_set: false });
    // What failed for the old receiver no longer counts, and the dot goes.
    await expect(channelRow(page, hook)).toHaveAttribute('data-channel-status', 'changed');
    await expect(channelRow(page, hook)).toContainText('No notifications since the change');
    await expect(sidebarLink(page).locator('[data-attention-dot]')).toHaveCount(0);

    // Add a place to send to.
    await page.locator('[data-channel-new]').click();
    const adding = sheet(page, 'new-channel');
    await adding.locator('[data-channel-new-name]').fill('Garage phone');
    await adding.getByRole('radio', { name: 'ntfy' }).click();
    await adding.locator('[data-receiver-server]').fill('http://127.0.0.1:9/');
    await adding.locator('[data-receiver-topic]').fill('has space');
    await adding.locator('[data-receiver-send]').click();
    await expect(adding.locator('[data-receiver-problem]')).toHaveText('The topic is 1 to 64 letters, digits, - or _.');
    await adding.locator('[data-receiver-topic]').fill('garage_fixture');
    await adding.locator('[data-receiver-send]').click();
    await expect(adding).toHaveCount(0);
    await expect(page.locator('[data-channel]', { hasText: 'Garage phone' })).toContainText('ntfy');

    // Add a Pushover place to send to, verify its fields, help link and Send Test (never contacting pushover.net).
    await page.locator('[data-channel-new]').click();
    await adding.locator('[data-channel-new-name]').fill('Pushover phone');
    await adding.getByRole('radio', { name: 'Pushover' }).click();
    await expect(adding.getByLabel('Application token')).toBeVisible();
    await expect(adding.getByLabel('User key')).toBeVisible();
    await expect(adding.getByLabel('Device (optional)')).toBeVisible();
    const priority = adding.getByLabel('Priority');
    await expect(priority.locator('option')).toHaveText(['Lowest', 'Low', 'Normal', 'High']);
    await expect(adding.locator('[data-pushover-help] a')).toHaveAttribute('href', 'https://pushover.net');
    await adding.getByLabel('Application token').fill('po_fixture_app_token');
    await adding.getByLabel('User key').fill('po_fixture_user_key');
    await adding.getByLabel('Device (optional)').fill('bad device');
    await adding.locator('[data-receiver-send]').click();
    await expect(adding.locator('[data-receiver-problem]')).toHaveText('The device name is 1 to 25 letters, digits, - or _.');
    await adding.getByLabel('Device (optional)').fill('iphone_fixture');
    await priority.selectOption({ label: 'High' });
    await adding.locator('[data-receiver-send]').click();
    await expect(adding).toHaveCount(0);
    const pushoverRow = page.locator('[data-channel]', { hasText: 'Pushover phone' });
    await expect(pushoverRow).toContainText('Pushover');
    const pushoverId = await pushoverRow.getAttribute('data-channel');
    expect(pushoverId).toBeTruthy();
    await page.route(`${fixture.origin}/v0/notification-channels/${pushoverId}/test`, (route) =>
      route.fulfill({ json: { delivered: true, status: 200, error: null } }));
    await pushoverRow.locator('[data-channel-test]').click();
    await expect(pushoverRow.locator('[data-test-line]')).toHaveText('Test sent. The receiver answered 200.');
    await page.unroute(`${fixture.origin}/v0/notification-channels/${pushoverId}/test`);
    await pushoverRow.locator('[data-channel-open]').click();
    await expect(channels.locator('[data-channel-app-token]')).toHaveText('Set');
    await expect(channels.locator('[data-channel-user-key]')).toHaveText('Set');
    await expect(channels).not.toContainText('po_fixture_app_token');
    await expect(channels).not.toContainText('po_fixture_user_key');
    await channels.getByRole('button', { name: 'Cancel' }).click();
    await expect(channels).toHaveCount(0);

    // Deleting a place a rule sends to is refused, with the rule named.
    await channelRow(page, phone).locator('[data-channel-open]').click();
    await channels.locator('[data-channel-delete]').click();
    const confirm = sheet(page, 'delete-channel');
    await expect(confirm).toContainText('People and vehicles at night sends here');
    await confirm.locator('[data-confirm]').click();
    await expect(confirm.locator('[data-delete-line]')).toHaveText(/sends here\. Send it somewhere else or delete it first\.$/);
    await confirm.getByRole('button', { name: 'Cancel' }).click();
    await expect(channelRow(page, phone)).toBeVisible();
    await check('channel sheets');
  });

  test('Send Test past its receipt window stays unresolved: Check Again sends nothing, and another test needs its confirmation', async ({ context, page }) => {
    await open(context, page);
    await page.clock.install();
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    const sent: string[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${phone}/test`, (route) => {
      sent.push(route.request().headers()['idempotency-key'] ?? '');
      return sent.length === 1 ? route.abort() : route.fulfill({ status: 409, json: { code: 'conflict', message: 'The first request is still running.' } });
    });
    const row = channelRow(page, phone);
    await row.locator('[data-channel-test]').click();
    await expect(row.locator('[data-test-line]')).toContainText('The server is still doing this.');
    expect(sent).toHaveLength(2);

    // A day on, less the margin: the receipt is too old to ask about. Check Again says so and sends nothing.
    await page.clock.setSystemTime(Date.now() + 23 * 60 * 60 * 1000 + 60_000);
    await row.locator('[data-channel-check]').click();
    await expect(row.locator('[data-test-line]')).toHaveText('This test can no longer be checked from here. Look in the receiving app or service to see whether it arrived.');
    expect(sent).toHaveLength(2);
    // Still unresolved: no plain Send Test, and Check Again is gone; another test is only behind its confirmation.
    await expect(row.locator('[data-channel-test]')).toHaveCount(0);
    await expect(row.locator('[data-channel-check]')).toHaveCount(0);
    await row.locator('[data-channel-test-another]').click();
    const another = sheet(page, 'send-another');
    await expect(another).toBeVisible();
    expect(sent).toHaveLength(2);
    await another.getByRole('button', { name: 'Cancel' }).click();
    await expect(another).toHaveCount(0);
    await page.waitForTimeout(500);
    expect(sent).toHaveLength(2);
    await expect(row.locator('[data-channel-test]')).toHaveCount(0);
    await page.unroute(`${fixture.origin}/v0/notification-channels/${phone}/test`);
    await check('send test past its window');
  });

  test('a change of sign-in ends the page and its sheets: a draft topic, a 401, another admin signs in, and the topic is gone', async ({ context, page }) => {
    // A sign-in of its own, so ending it leaves the other tests' cookie alone.
    const before = new Set((await fixture.api<{ items: { id: string }[] }>('GET', '/devices')).value.items.map((item) => item.id));
    const own = await fixture.sessionCookie();
    const device = (await fixture.api<{ items: { id: string }[] }>('GET', '/devices')).value.items.find((item) => !before.has(item.id));
    expect(device).toBeDefined();
    await open(context, page, { width: 1440, height: 900 }, own);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await page.locator('[data-channel-new]').click();
    const adding = sheet(page, 'new-channel');
    await adding.locator('[data-channel-new-name]').fill('Draft');
    await adding.getByRole('radio', { name: 'ntfy' }).click();
    await adding.locator('[data-receiver-server]').fill('http://127.0.0.1:9/');
    await adding.locator('[data-receiver-topic]').fill('draft_topic_of_the_first_admin');

    // The session ends on the server, and the sign-in sheet comes up.
    await fixture.api('DELETE', '/devices/' + device!.id);
    // Whatever learns it first (the event socket, or the read of /session a visible page makes), the sign-in ends.
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    const signedOut = page.getByRole('dialog', { name: 'You’ve been signed out' });
    await expect(signedOut).toBeVisible();
    // Already gone behind the sheet: the draft and its topic.
    await expect(adding).toHaveCount(0);

    // Another admin signs in on the same page.
    const other = randomUUID();
    await fixture.user(other, { role: 'admin', name: 'Other admin', grants: [] });
    await signedOut.getByRole('textbox', { name: 'Invitation code' }).fill(await fixture.invitation(other));
    await signedOut.getByRole('button', { name: 'Sign in' }).click();
    await expect(signedOut).toHaveCount(0);
    await expect(channelRow(page, phone)).toBeVisible();
    await expect(adding).toHaveCount(0);
    const typed = await page.locator('input').evaluateAll((inputs) => inputs.some((input) => (input as HTMLInputElement).value.includes('draft_topic')));
    expect(typed).toBe(false);
    expect(await page.content()).not.toContain('draft_topic');
  });

  test('an unclear Replace Receiver that then finds another admin’s receiver shows the review and sends nothing more', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    const start = await channel(phone);
    await channelRow(page, phone).locator('[data-channel-open]').click();
    await sheet(page, 'channel').locator('[data-replace-receiver]').click();
    const receiver = sheet(page, 'receiver');
    await receiver.locator('[data-receiver-server]').fill('http://127.0.0.1:9/');
    await receiver.locator('[data-receiver-topic]').fill('mine_never_sent');

    // The PUT is lost on its way, and meanwhile another admin replaces the receiver (without a token).
    const puts: { match: string | undefined }[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${phone}`, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      puts.push({ match: route.request().headers()['if-match'] });
      await fixture.api('PUT', `/notification-channels/${phone}`, { name: start.value.name, type: 'ntfy', settings: { server: 'http://127.0.0.1:9/', topic: 'theirs_fixture' } }, { 'If-Match': `"${start.version}"` });
      return route.abort();
    });
    await receiver.locator('[data-receiver-send]').click();
    await expect(receiver.locator('[data-receiver-review="unclear"]')).toBeVisible();
    await expect(receiver.locator('[data-receiver-now]')).toHaveText(`Now: “${start.value.name}”, ntfy.`);
    await expect(receiver.locator('[data-receiver-send]')).toHaveText('Replace Receiver Anyway');
    expect(puts).toEqual([{ match: `"${start.version}"` }]);
    await page.waitForTimeout(1_500);
    expect(puts).toHaveLength(1);
    expect((await channel(phone))).toMatchObject({ version: start.version + 1, value: { token_set: false } });
    await page.unroute(`${fixture.origin}/v0/notification-channels/${phone}`);
    await receiver.getByRole('button', { name: 'Cancel' }).click();
    await expect(receiver).toHaveCount(0);
    await check('unclear receiver');
  });

  test('Show All shows only its own opening’s answer: reopened, a failed read shows the compact rows and the failure line', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const many = Array.from({ length: 12 }, (_, i) => delivery(100 - i, phone, night, 'delivered'));
    let wideReads = 0;
    let releaseCompact: (() => void) | null = null;
    let holdCompact = false;
    await page.route(`${fixture.origin}/v0/notification-deliveries**`, async (route) => {
      const params = new URL(route.request().url()).searchParams;
      if (params.get('channel_id')) return route.fallback();
      if (params.get('limit') === '500') {
        wideReads += 1;
        return wideReads === 1 ? route.fulfill({ json: { items: many } }) : route.fulfill({ status: 500, json: { code: 'internal', message: 'Internal.' } });
      }
      if (holdCompact) {
        await new Promise<void>((done) => { releaseCompact = done; });
        return route.fulfill({ json: { items: many.slice(0, 3) } }).catch(() => {});
      }
      return route.fallback();
    });
    await page.goto(`${fixture.origin}/settings/notifications`);
    const rows = page.locator('[data-delivery]');
    await page.locator('[data-recent-all]').click();
    await expect(rows).toHaveCount(12);
    // Closed while the compact read is held, and opened again before it answers: the new expanded read fails.
    holdCompact = true;
    await page.locator('[data-recent-all]').click();
    await expect.poll(() => releaseCompact !== null).toBe(true);
    await page.locator('[data-recent-all]').click();
    await expect.poll(() => wideReads).toBe(2);
    await expect(page.locator('[data-recent-all-failed]')).toBeVisible();
    await expect(rows).toHaveCount(5);
    releaseCompact!();
    holdCompact = false;
    await page.unrouteAll({ behavior: 'ignoreErrors' });
    await check('show all reopened');
  });

  /**
   * Replace Receiver on Phone whose PUT is lost: the follow-up GET is held. Returns the GETs started and those the page
   * cancelled, and how to let the held one go.
   */
  async function lostReceiverPut(page: Page) {
    const url = `${fixture.origin}/v0/notification-channels/${phone}`;
    const gets: number[] = [];
    const cancelled: string[] = [];
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    page.on('requestfailed', (request) => { if (request.url() === url && request.method() === 'GET') cancelled.push(request.failure()?.errorText ?? ''); });
    await page.route(url, async (route) => {
      if (route.request().method() === 'PUT') return route.abort();
      if (route.request().method() !== 'GET') return route.fallback();
      gets.push(Date.now());
      await held;
      return route.continue().catch(() => {});
    });
    await channelRow(page, phone).locator('[data-channel-open]').click();
    await sheet(page, 'channel').locator('[data-replace-receiver]').click();
    const receiver = sheet(page, 'receiver');
    await receiver.locator('[data-receiver-server]').fill('http://127.0.0.1:9/');
    await receiver.locator('[data-receiver-topic]').fill('lost_on_the_way');
    await receiver.locator('[data-receiver-send]').click();
    await expect.poll(() => gets.length).toBe(1);
    return { gets, cancelled, release, url };
  }

  test('a lost receiver PUT: leaving Notifications lets its confirming GET finish once', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    const lost = await lostReceiverPut(page);
    expect(lost.cancelled).toEqual([]);
    // The sheet keeps the rest of the page inert, so the address changes as Back would: the router hears popstate.
    await page.evaluate(() => {
      history.pushState(null, '', '/settings/cameras');
      dispatchEvent(new PopStateEvent('popstate'));
    });
    await expect(page.getByRole('heading', { level: 1, name: 'Cameras' })).toBeVisible();
    await expect(sheet(page, 'receiver')).toHaveCount(0);
    const answer = page.waitForResponse((response) => response.url() === lost.url && response.request().method() === 'GET');
    lost.release();
    expect((await answer).ok()).toBe(true);
    await expect(page.locator('[data-settings-unsaved]')).toContainText("Couldn't confirm this change was saved.");
    expect(lost.gets).toHaveLength(1);
    expect(lost.cancelled).toEqual([]);
    await page.unrouteAll({ behavior: 'ignoreErrors' });
  });

  test('a lost receiver PUT: the sign-in ending cancels its follow-up GET, and no other one starts', async ({ context, page }) => {
    const before = new Set((await fixture.api<{ items: { id: string }[] }>('GET', '/devices')).value.items.map((item) => item.id));
    const own = await fixture.sessionCookie();
    const device = (await fixture.api<{ items: { id: string }[] }>('GET', '/devices')).value.items.find((item) => !before.has(item.id));
    expect(device).toBeDefined();
    await open(context, page, { width: 1440, height: 900 }, own);
    await page.goto(`${fixture.origin}/settings/notifications`);
    const lost = await lostReceiverPut(page);
    await fixture.api('DELETE', '/devices/' + device!.id);
    // Whatever learns it first (the event socket, or the read of /session a visible page makes), the sign-in ends.
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await expect(page.getByRole('dialog', { name: 'You’ve been signed out' })).toBeVisible();
    await expect.poll(() => lost.cancelled.length).toBe(1);
    lost.release();
    await page.waitForTimeout(1_500);
    expect(lost.gets).toHaveLength(1);
    await page.unrouteAll({ behavior: 'ignoreErrors' });
  });

  test('Delete: a changed rule needs fresh confirmation, and one deleted elsewhere says so', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const first = randomUUID();
    const second = randomUUID();
    const temp = (name: string): NotificationRule => ({ name, enabled: false, channel_ids: [hook], cameras: [], classes: [], zones: [], kinds: ['motion'], schedule: null, cooldown_us: 0 });
    await put(`/notification-rules/${first}`, temp('Temporary'));
    await put(`/notification-rules/${second}`, temp('Short-lived'));
    await page.goto(`${fixture.origin}/settings/notifications`);

    // Renamed on another device while the confirmation is open.
    await ruleRow(page, first).locator('[data-rule-open]').click();
    await sheet(page, 'rule').locator('[data-rule-delete]').click();
    const confirm = sheet(page, 'delete-rule');
    await expect(confirm.getByRole('heading', { name: 'Delete “Temporary”?' })).toBeVisible();
    await fixture.api('PUT', `/notification-rules/${first}`, temp('Temporary, renamed'), { 'If-Match': '"1"' });
    // Once the new version is known, ask again before sending any DELETE.
    await expect(ruleRow(page, first).locator('[data-rule-open]')).toContainText('Temporary, renamed');
    const deletes: (string | undefined)[] = [];
    page.on('request', (request) => { if (request.method() === 'DELETE' && request.url().endsWith(first)) deletes.push(request.headers()['if-match']); });
    await confirm.locator('[data-confirm]').click();
    await expect(confirm.getByRole('heading', { name: 'Delete “Temporary, renamed”?' })).toBeVisible();
    await expect(confirm.locator('[data-delete-line]')).toHaveText('It was changed on another device, so it wasn’t deleted. This is it now: delete it if you still want to.');
    await confirm.locator('[data-confirm]').click();
    await expect(ruleRow(page, first)).toHaveCount(0);
    await expect(confirm).toHaveCount(0);
    expect(deletes).toEqual(['"2"']);

    // Deleted on another device while the confirmation is open.
    await ruleRow(page, second).locator('[data-rule-open]').click();
    await sheet(page, 'rule').locator('[data-rule-delete]').click();
    await expect(confirm.getByRole('heading', { name: 'Delete “Short-lived”?' })).toBeVisible();
    await fixture.api('DELETE', `/notification-rules/${second}`, undefined, { 'If-Match': '"1"' });
    await expect(ruleRow(page, second)).toHaveCount(0);
    await confirm.locator('[data-confirm]').click();
    await expect(confirm.locator('[data-delete-line]')).toHaveText('Already deleted on another device.');
    await confirm.locator('[data-delete-close]').click();
    await expect(confirm).toHaveCount(0);
    await check('delete confirmations');
  });

  test('a delete’s late answer goes only to its own row: never to the confirmation opened since', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    const a = randomUUID();
    const b = randomUUID();
    const temp = (name: string): NotificationRule => ({ name, enabled: false, channel_ids: [hook], cameras: [], classes: [], zones: [], kinds: ['motion'], schedule: null, cooldown_us: 0 });
    await put(`/notification-rules/${a}`, temp('Alpha'));
    await put(`/notification-rules/${b}`, temp('Bravo'));
    await page.goto(`${fixture.origin}/settings/notifications`);
    const confirm = sheet(page, 'delete-rule');

    /** Confirms deleting A with its DELETE held, cancels, and opens B's confirmation; returns how to let A's DELETE go. */
    async function deleteAThenOpenB(name: string) {
      let release!: () => void;
      const held = new Promise<void>((done) => { release = done; });
      let started = false;
      await page.route(`${fixture.origin}/v0/notification-rules/${a}`, async (route) => {
        if (route.request().method() !== 'DELETE') return route.fallback();
        started = true;
        await held;
        return route.continue();
      });
      await ruleRow(page, a).locator('[data-rule-open]').click();
      await sheet(page, 'rule').locator('[data-rule-delete]').click();
      await expect(confirm.getByRole('heading', { name: `Delete “${name}”?` })).toBeVisible();
      await confirm.locator('[data-confirm]').click();
      await expect.poll(() => started).toBe(true);
      await confirm.getByRole('button', { name: 'Cancel' }).click();
      await expect(confirm).toHaveCount(0);
      await ruleRow(page, b).locator('[data-rule-open]').click();
      await sheet(page, 'rule').locator('[data-rule-delete]').click();
      await expect(confirm.getByRole('heading', { name: 'Delete “Bravo”?' })).toBeVisible();
      return release;
    }

    // A late 412: B's confirmation is untouched, and A's row says it wasn't deleted.
    let release = await deleteAThenOpenB('Alpha');
    await fixture.api('PUT', `/notification-rules/${a}`, temp('Alpha, renamed'), { 'If-Match': '"1"' });
    release();
    await expect(ruleRow(page, a).locator('[data-delete-row-line]')).toHaveText('It was changed on another device, so it wasn’t deleted.');
    await expect(confirm.getByRole('heading', { name: 'Delete “Bravo”?' })).toBeVisible();
    await expect(confirm.locator('[data-delete-line]')).toHaveCount(0);
    await expect(confirm.locator('[data-confirm]')).toBeEnabled();
    await confirm.getByRole('button', { name: 'Cancel' }).click();
    await page.unroute(`${fixture.origin}/v0/notification-rules/${a}`);

    // A late success: B's confirmation stays open, and A's row goes.
    release = await deleteAThenOpenB('Alpha, renamed');
    release();
    await expect(ruleRow(page, a)).toHaveCount(0);
    await page.waitForTimeout(300);
    await expect(confirm.getByRole('heading', { name: 'Delete “Bravo”?' })).toBeVisible();
    await confirm.getByRole('button', { name: 'Cancel' }).click();
    await expect(confirm).toHaveCount(0);
    await page.unroute(`${fixture.origin}/v0/notification-rules/${a}`);
    await fixture.api('DELETE', `/notification-rules/${b}`, undefined, { 'If-Match': '"1"' });
    await check('late delete answers');
  });

  test('keyboard: Events and a receiver’s kind are radio groups with arrow keys, and pickers say their field', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await ruleRow(page, night).locator('[data-rule-open]').click();
    const rules = sheet(page, 'rule');
    const events = rules.locator('[data-rule-events]');
    await events.getByRole('radio', { name: 'People, vehicles or animals' }).focus();
    await page.keyboard.press('ArrowRight');
    await expect(events.getByRole('radio', { name: 'Plain motion' })).toBeChecked();
    await expect(events.getByRole('radio', { name: 'Plain motion' })).toBeFocused();
    await page.keyboard.press('ArrowRight');
    await expect(events.getByRole('radio', { name: 'Any event' })).toBeChecked();
    await page.keyboard.press('Tab');
    expect(await events.evaluate((group) => group.contains(document.activeElement))).toBe(false);
    await page.keyboard.press('Shift+Tab');
    await expect(events.getByRole('radio', { name: 'Any event' })).toBeFocused();
    await expect(rules.getByRole('button', { name: /^Cameras: / })).toBeVisible();
    await expect(rules.getByRole('button', { name: 'Zones: Any zone' })).toBeVisible();
    await rules.locator('[data-rule-cancel]').click();
    await rules.locator('[data-discard]').click();
    await expect(rules).toHaveCount(0);

    await page.locator('[data-channel-new]').click();
    const adding = sheet(page, 'new-channel');
    const kind = adding.locator('[data-receiver-kind]');
    await kind.getByRole('radio', { name: 'ntfy' }).click();
    await page.keyboard.press('ArrowRight');
    await expect(kind.getByRole('radio', { name: 'Webhook' })).toBeChecked();
    await expect(adding.locator('[data-receiver-url]')).toBeVisible();
    // Each radio group is one Tab stop: Tab leaves the group, Shift-Tab comes back to its checked radio.
    await page.keyboard.press('Tab');
    expect(await page.evaluate(() => (document.activeElement as HTMLInputElement | null)?.type === 'radio')).toBe(false);
    await page.keyboard.press('Shift+Tab');
    await expect(kind.getByRole('radio', { name: 'Webhook' })).toBeFocused();
    await expect(kind.locator('input[tabindex="0"]')).toHaveCount(1);
    await adding.getByRole('button', { name: 'Cancel' }).click();
    await expect(adding).toHaveCount(0);

    // The review's choices too: one Tab stop each, the picked side, and the arrows move between them.
    const review = await ruleReview(page);
    const fieldsets = review.rules.locator('[data-review-field]');
    const count = await fieldsets.count();
    expect(count).toBeGreaterThan(1);
    for (let i = 0; i < count; i++) await expect(fieldsets.nth(i).locator('input[tabindex="0"]')).toHaveCount(1);
    const first = fieldsets.nth(0);
    await first.getByRole('radio').first().focus();
    await page.keyboard.press('Tab');
    expect(await first.evaluate((fieldset) => fieldset.contains(document.activeElement))).toBe(false);
    await page.keyboard.press('Shift+Tab');
    await expect(first.getByRole('radio').first()).toBeFocused();
    await page.keyboard.press('ArrowDown');
    await expect(first.getByRole('radio').nth(1)).toBeChecked();
    await expect(first.getByRole('radio').nth(1)).toHaveAttribute('tabindex', '0');
    await expect(first.getByRole('radio').nth(0)).toHaveAttribute('tabindex', '-1');
    await review.done();
    await check('keyboard');
  });

  test('on a phone: the page, and the rule sheet as a bottom sheet with its buttons stacked, main on top', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/notifications`);
    await expect(page.locator('[data-settings-back]')).toBeVisible();
    await ruleRow(page, night).locator('[data-rule-open]').click();
    const rules = sheet(page, 'rule');
    const box = await rules.boundingBox();
    expect(box && Math.round(box.width)).toBe(390);
    const save = await rules.locator('[data-rule-save]').boundingBox();
    const cancel = await rules.locator('[data-rule-cancel]').boundingBox();
    expect(save && cancel && save.y < cancel.y).toBe(true);
    // Seen top to bottom in the order Tab takes them, the order they are in.
    const footer = async (scope: ReturnType<typeof sheet>) => scope.locator('[data-nf-footer] button').evaluateAll((buttons) => buttons.map((button) => button.getBoundingClientRect().top));
    const tops = await footer(rules);
    expect(tops).toHaveLength(3);
    expect([...tops].sort((a, b) => a - b)).toEqual(tops);
    // Every control in the sheet is at least 44 px tall: radios, chips, days, pickers, fields, buttons, and a switch by the label around it.
    const short = await rules.locator('button:visible, select:visible, input:visible:not([type="radio"]):not(.nf-switch-hit *), label.nf-seg-option, label.nf-switch-hit').evaluateAll((controls) =>
      controls.map((control) => ({ what: control.outerHTML.slice(0, 60), height: control.getBoundingClientRect().height })).filter((control) => control.height < 43.5));
    expect(short).toEqual([]);
    // A picker's rows too, on a phone layout whatever the pointer.
    await rules.locator('[data-pick="cameras"] .summary').click();
    const rows = await rules.locator('[data-pick="cameras"] label.item').evaluateAll((labels) => labels.map((label) => label.getBoundingClientRect().height));
    expect(rows.length).toBeGreaterThan(1);
    expect(rows.filter((height) => height < 43.5)).toEqual([]);
    await rules.locator('[data-rule-cancel]').click();
    await expect(rules).toHaveCount(0);
    // The rule review's choices.
    const review = await ruleReview(page);
    const choices = await review.rules.locator('[data-review-field] label').evaluateAll((labels) => labels.map((label) => label.getBoundingClientRect().height));
    expect(choices.length).toBeGreaterThan(1);
    expect(choices.filter((height) => height < 43.5)).toEqual([]);
    await review.done();
    // The channel review's choices: renamed here while another device renamed it.
    const was = await channel(phone);
    await channelRow(page, phone).locator('[data-channel-open]').click();
    const renaming = sheet(page, 'channel');
    await renaming.locator('[data-channel-name]').fill('Mine');
    await fixture.api('PUT', `/notification-channels/${phone}`, { name: 'Theirs', type: 'ntfy' }, { 'If-Match': `"${was.version}"` });
    await renaming.locator('[data-channel-rename]').click();
    await expect(renaming.locator('[data-channel-review]')).toBeVisible();
    const picks = await renaming.locator('[data-channel-review] label').evaluateAll((labels) => labels.map((label) => label.getBoundingClientRect().height));
    expect(picks).toHaveLength(2);
    expect(picks.filter((height) => height < 43.5)).toEqual([]);
    await renaming.getByRole('button', { name: 'Cancel' }).click();
    const leave = renaming.locator('[data-discard]');
    if (await leave.count()) await leave.click();
    await expect(renaming).toHaveCount(0);
    await fixture.api('PUT', `/notification-channels/${phone}`, { name: was.value.name, type: 'ntfy' }, { 'If-Match': `"${was.version + 1}"` });

    // The shared confirmations Tab in the order a phone shows them, top to bottom (fixed on main).
    async function tabsAsSeen(confirm: ReturnType<typeof sheet>) {
      const buttons = confirm.locator('[data-sheet-buttons] button');
      const seen = await buttons.evaluateAll((all) => all.map((button) => ({ text: button.textContent?.trim() ?? '', top: button.getBoundingClientRect().top }))
        .sort((x, y) => x.top - y.top).map((button) => button.text));
      expect(seen).toHaveLength(2);
      await confirm.getByRole('button', { name: seen[0], exact: true }).focus();
      await page.keyboard.press('Tab');
      await expect(confirm.getByRole('button', { name: seen[1], exact: true })).toBeFocused();
      return seen;
    }
    await ruleRow(page, night).locator('[data-rule-open]').click();
    await sheet(page, 'rule').locator('[data-rule-delete]').click();
    const deleting = sheet(page, 'delete-rule');
    expect(await tabsAsSeen(deleting)).toEqual(['Delete Rule', 'Cancel']);
    await deleting.getByRole('button', { name: 'Cancel' }).click();
    await expect(deleting).toHaveCount(0);
    const sent: string[] = [];
    await page.route(`${fixture.origin}/v0/notification-channels/${phone}/test`, (route) => {
      sent.push(route.request().headers()['idempotency-key'] ?? '');
      return sent.length === 1 ? route.abort() : route.fulfill({ status: 409, json: { code: 'conflict', message: 'The first request is still running.' } });
    });
    await channelRow(page, phone).locator('[data-channel-test]').click();
    await channelRow(page, phone).locator('[data-channel-test-another]').click();
    const another = sheet(page, 'send-another');
    expect(await tabsAsSeen(another)).toEqual(['Send Another Test', 'Cancel']);
    await another.getByRole('button', { name: 'Cancel' }).click();
    await expect(another).toHaveCount(0);
    expect(sent).toHaveLength(2);
    await page.unroute(`${fixture.origin}/v0/notification-channels/${phone}/test`);
    // The rule's switch and the channel sheet's Replace Receiver… are big enough for a finger too.
    const hit = await ruleRow(page, night).locator('.nf-switch-hit').boundingBox();
    expect(hit && hit.width >= 44 && hit.height >= 44).toBe(true);
    await channelRow(page, phone).locator('[data-channel-open]').click();
    const channels = sheet(page, 'channel');
    expect((await channels.locator('[data-replace-receiver]').boundingBox())!.height).toBeGreaterThanOrEqual(44);
    const order = await footer(channels);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    await channels.getByRole('button', { name: 'Cancel' }).click();
    await check('phone');
  });

  test('saves the owner’s screenshots at 1440×900 and on a phone in portrait, with no camera picture', async ({ browser, browserName }) => {
    const dir = process.env.SW_SETTINGS_SHOTS;
    test.skip(!dir || browserName !== 'chromium', 'set SW_SETTINGS_SHOTS to a directory to save the screenshots (Chrome only)');
    const refused: string[] = [];
    const sockets: string[] = [];
    async function guard(context: BrowserContext, page: Page) {
      await context.route('**/*', (route) => {
        const request = route.request();
        const kind = request.resourceType();
        if ((kind === 'image' || kind === 'media') && !new URL(request.url()).pathname.endsWith('.svg')) {
          refused.push(request.url());
          return route.abort();
        }
        return route.fallback();
      });
      page.on('websocket', (socket) => sockets.push(new URL(socket.url()).pathname));
    }
    const shots = async (page: Page, prefix: string) => {
      await page.goto(`${fixture.origin}/settings/notifications`);
      await expect(settingsPage(page)).toBeVisible();
      await expect(channelRow(page, hook)).toHaveAttribute('data-channel-status', 'failing');
      await page.screenshot({ path: `${dir}/${prefix}-notifications.png` });
      await ruleRow(page, night).locator('[data-rule-open]').click();
      await expect(sheet(page, 'rule')).toBeVisible();
      await page.screenshot({ path: `${dir}/${prefix}-rule.png` });
      await sheet(page, 'rule').locator('[data-rule-cancel]').click();
      await channelRow(page, hook).locator('[data-channel-open]').click();
      await expect(sheet(page, 'channel')).toBeVisible();
      await page.screenshot({ path: `${dir}/${prefix}-channel.png` });
      await sheet(page, 'channel').getByRole('button', { name: 'Cancel' }).click();
    };

    const desk = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    const page = await desk.newPage();
    await open(desk, page);
    await guard(desk, page);
    await shots(page, 'settings-1440');
    await desk.close();

    const phoneContext = await browser.newContext({
      ignoreHTTPSErrors: true, hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 }, deviceScaleFactor: 3,
    });
    const small = await phoneContext.newPage();
    await open(phoneContext, small, { width: 390, height: 844 });
    await guard(phoneContext, small);
    await shots(small, 'settings-phone');
    await phoneContext.close();

    expect(refused).toEqual([]);
    expect(sockets.filter((path) => path !== '/v0/events')).toEqual([]);
  });
});
