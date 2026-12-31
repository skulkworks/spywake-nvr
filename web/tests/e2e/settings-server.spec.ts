import { expect, test, type BrowserContext, type Cookie, type Page, type Route } from '@playwright/test';
import { randomUUID } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import type { Info, Item_for_User, Status } from '../../src/lib/sw/api';
import { RecorderFixture, root, useLoopbackApp } from './fixture';

// Passwords are typed in this spec: no trace is kept, even of a failure, so no typed value can be in one.
// Playwright takes the trace setting only at the top of a file.
test.use({ trace: 'off' });

// Settings → Server, This device and Account, in Chrome and
// WebKit, against the fixture server built with its test hooks: About and Health, Restart's "Restarting…" until a newer
// start (and what it says when none comes), Export, Import's preview with a blocker, a 412 making a fresh
// preview, the password sheet after an import with each login's own outcome, This
// device's settings round trip while the server isn't answering, a viewer's two sections and granted cameras, and the
// phone layout. Restart restarts recording in this fixture's server only. Every context goes through useLoopbackApp
// before its first page, so nothing outside 127.0.0.1 is contacted. No page here shows a camera's picture.

const settingsPage = (page: Page, id: string) => page.locator(`[data-settings-page="${id}"]`);
const links = (page: Page) => page.locator('nav[data-settings-nav] a[data-settings-link]');
const link = (page: Page, id: string) => page.locator(`nav[data-settings-nav] a[data-settings-link="${id}"]`);
const row = (page: Page, id: string) => page.locator(`[data-settings-row="${id}"]`);
const dialog = (page: Page, name: string) => page.locator(`[data-settings-dialog="${name}"]`);
const banner = (page: Page) => page.locator('[data-offline-banner]');

/** Page errors and console errors; `check` expects none but those `allowed`. */
async function watch(page: Page, allowed: readonly RegExp[] = []) {
  const errors: string[] = [];
  page.on('pageerror', (error) => errors.push(`page: ${error.message}`));
  page.on('console', (message) => {
    const text = message.text();
    if (message.type() === 'error' && !allowed.some((pattern) => pattern.test(text))) errors.push(`console: ${text}`);
  });
  return (where: string) => expect(errors, where).toEqual([]);
}

/** The settings file as the server exports it at `schema`, read in the page with its cookie, and its version. */
async function exported(page: Page, schema = 2) {
  return page.evaluate(async (at) => {
    const response = await fetch(`/v0/configuration${at ? `?schema=${at}` : ''}`, { credentials: 'same-origin', cache: 'no-store' });
    return { text: await response.text(), etag: response.headers.get('ETag') ?? '' };
  }, schema);
}

/** Whether `line` is the header of a table of camera `id` (`[cameras.<id>]`, its key quoted or bare), or of one under it. */
const cameraTable = (line: string, id: string, own = false) =>
  new RegExp(`^\\[\\[?cameras\\.("?)${id}\\1${own ? '\\]$' : '(\\]|\\.)'}`).test(line);

/** The file without one camera's tables, nor its place in the camera order: the server has a camera the file leaves out. */
function withoutCamera(toml: string, id: string): string {
  let skip = false;
  return toml.split('\n').flatMap((line) => {
    if (/^\[/.test(line)) skip = cameraTable(line, id);
    if (skip) return [];
    return [/^camera_order\s*=/.test(line) ? line.replace(new RegExp(`"${id}",?\\s*`), '') : line];
  }).join('\n');
}

/** The file with new logins, and the first camera using the first of them. */
function withLogins(toml: string, cameraId: string, logins: readonly { id: string; name: string }[]): string {
  const lines = toml.split('\n');
  const at = lines.findIndex((line) => cameraTable(line, cameraId, true));
  if (at < 0) throw new Error('No such camera in the file.');
  // The camera's own table runs to the next header: its login, if it has one, is replaced there.
  const end = lines.findIndex((line, index) => index > at && line.startsWith('['));
  const own = lines.slice(at + 1, end < 0 ? undefined : end).filter((line) => !line.startsWith('credential_id'));
  const out = [...lines.slice(0, at + 1), `credential_id = "${logins[0].id}"`, ...own, ...(end < 0 ? [] : lines.slice(end))];
  for (const login of logins) out.push('', `[credentials."${login.id}"]`, `name = "${login.name}"`, 'username = "fixture"');
  return out.join('\n') + '\n';
}

/** Picks `text` as `name` in the Import file picker. */
async function pick(page: Page, name: string, text: string) {
  await page.locator('[data-import-file]').setInputFiles({ name, mimeType: 'application/toml', buffer: Buffer.from(text) });
}

test('outside access starts off, shows the assigned port and explains manual forwarding', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    let enabled = false;
    let outside = false;
    let version = 1;
    let port = 8765;
    let automatic = true;
    let manualCleanup = false;
    let published = false;
    let lastTest: string | null = null;
    let nameHealth = 'working';
    let certificate = 'ready';
    const status = () => {
      const effective = automatic ? 50444 : port;
      return {
        enabled, version, certificate, cleanup_pending: false, name_health: enabled ? nameHealth : null,
        outside: {
          enabled: outside, external_port: port, mapped_port: automatic && outside ? effective : null,
          mapping: outside ? automatic ? 'nat_pmp' : 'manual' : 'disabled',
          public_address: outside && published ? '8.1.×.×' : null,
          cleanup_warning: manualCleanup ? "Remove the manual port forward on your router." : null,
          forward_to: outside ? '10.0.0.2:8765' : null,
          url: outside ? `https://abcdefgh23.spywake.me:${effective}/` : null,
          last_test: lastTest ? { result: lastTest, at_us: 1 } : null,
        },
      };
    };
    await page.route('**/v0/remote-access', (route) => {
      if (route.request().method() === 'PUT') {
        expect(route.request().headers()['if-match']).toBe(`"${version}"`);
        const input = route.request().postDataJSON();
        enabled = input.enabled ?? enabled;
        if (input.outside_enabled === false && !automatic) manualCleanup = true;
        outside = input.outside_enabled ?? outside;
        if (input.external_port) {
          port = input.external_port;
          automatic = false;
          lastTest = null;
        }
        version += 1;
      }
      return route.fulfill({ json: status() });
    });
    let testResult = 'ok';
    let finishTest: (() => void) | undefined;
    await page.route('**/v0/remote-access/test', async (route) => {
      expect(route.request().method()).toBe('POST');
      if (testResult === 'ok') await new Promise<void>((resolve) => { finishTest = resolve; });
      lastTest = testResult;
      await route.fulfill({ json: { result: testResult, detail: '' } });
    });
    await page.goto(`${fixture.origin}/settings/server`);
    const toggle = page.getByRole('switch', { name: 'Reach this server from outside your home' });
    const nameRow = row(page, 'health-name');
    const outsideRow = row(page, 'health-outside-access');
    const healthState = (name: string) => page.locator(`[data-health="${name}"]`);
    await expect(nameRow).toHaveCount(0);
    await expect(outsideRow).toHaveCount(0);
    await expect(toggle).toBeDisabled();
    await expect(toggle).not.toBeChecked();
    await expect(row(page, 'spywake-outside')).toContainText('their password and an emailed code');
    await page.getByRole('switch', { name: 'Use a spywake.me name' }).click();
    await expect(toggle).toBeEnabled();
    await expect(nameRow).toContainText('Name');
    await expect(healthState('name')).toHaveText('Working');
    await expect(healthState('name')).toHaveAttribute('data-health-tone', 'good');
    for (const [state, label, tone] of [
      ['renewing_certificate', 'Renewing certificate', 'slow'],
      ['name_service_unreachable', 'Retrying', 'slow'],
      ['retrying_registration', 'Retrying', 'slow'],
      ['certificate_expired', 'Certificate expired', 'bad'],
    ]) {
      nameHealth = state;
      await expect(healthState('name')).toHaveText(label, { timeout: 4_000 });
      await expect(healthState('name')).toHaveAttribute('data-health-tone', tone, { timeout: 1_000 });
      if (state === 'retrying_registration') {
        await expect(nameRow).toContainText('The server could not register the name.');
      }
    }
    await toggle.click();
    await expect(toggle).toBeChecked();
    await expect(row(page, 'spywake-external-port')).toContainText('Your router chose port 50444 instead of 8765.');
    const publicRow = row(page, 'spywake-public-url');
    const testButton = publicRow.getByRole('button', { name: 'Test', exact: true });
    await expect(publicRow).toContainText('Publishing the public address…');
    await expect(healthState('outside-access')).toHaveText('Setting up');
    await expect(healthState('outside-access')).toHaveAttribute('data-health-tone', 'slow');
    expect(await page.locator('[data-health]').evaluateAll((rows) =>
      rows.map((row) => row.getAttribute('data-health')).slice(-3)
    )).toEqual(['index', 'name', 'outside-access']);
    await expect(page.getByRole('button', { name: 'Copy public address' })).toHaveCount(0);
    await expect(testButton).toHaveCount(0);
    published = true;
    await expect(row(page, 'spywake-public-ip')).toContainText('8.1.×.×');
    await expect(row(page, 'spywake-public-url')).toContainText('https://abcdefgh23.spywake.me:50444/');
    await expect(page.getByRole('button', { name: 'Copy public address' })).toBeEnabled();
    await testButton.click();
    await expect(publicRow.getByRole('button', { name: 'Testing…', exact: true })).toBeDisabled();
    await expect.poll(() => Boolean(finishTest)).toBe(true);
    finishTest?.();
    await expect(publicRow).toContainText('Works. This server answered on its public address.');
    await expect(healthState('outside-access')).toHaveText('Working');
    await expect(healthState('outside-access')).toHaveAttribute('data-health-tone', 'good');
    lastTest = null;
    await expect(publicRow).not.toContainText('Works. This server answered on its public address.', { timeout: 4_000 });
    certificate = 'pending';
    for (const [result, message, label, tone] of [
      ['refused', "Couldn't connect. Check the router forwards port 50444 to the server's computer. Some routers don't let devices at home use the public address; if so, try your phone with Wi-Fi off.", "Couldn't verify from home", 'slow'],
      ['timed_out', "Couldn't connect. Check the router forwards port 50444 to the server's computer.", "Couldn't verify from home", 'slow'],
      ['certificate', "The certificate for this address isn't ready yet. Try again in a few minutes.", 'Setting up', 'slow'],
      ['other_server', 'Something else answered on this address and port.', 'Not reachable', 'bad'],
    ]) {
      testResult = result;
      await testButton.click();
      await expect(publicRow).toContainText(message);
      await expect(healthState('outside-access')).toHaveText(label, { timeout: 4_000 });
      await expect(healthState('outside-access')).toHaveAttribute('data-health-tone', tone, { timeout: 1_000 });
      await expect(outsideRow).toContainText(message);
    }

    certificate = 'ready';
    testResult = 'certificate';
    await testButton.click();
    await expect(outsideRow).toContainText("The certificate for this address isn't ready yet.");
    await expect(healthState('outside-access')).toHaveAttribute('data-health-tone', 'bad');

    await page.getByRole('spinbutton', { name: 'External port' }).fill('50445');
    await row(page, 'spywake-external-port').getByRole('button', { name: 'Save' }).click();
    await expect(row(page, 'spywake-port-mapping')).toContainText('Forward external TCP port 50445 to 10.0.0.2:8765');
    await expect(healthState('outside-access')).toHaveText('Forward the port on your router');
    await expect(healthState('outside-access')).toHaveAttribute('data-health-tone', 'slow');
    await toggle.click();
    await expect(toggle).not.toBeChecked();
    await expect(row(page, 'spywake-public-url')).toHaveCount(0);
    await expect(outsideRow).toHaveCount(0);
    await expect(row(page, 'spywake-router-cleanup')).toContainText('Remove the manual port forward on your router.');
  } finally {
    await fixture.close();
  }
});

test('hides a displayed recovery code after another tab replaces it', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    const url = 'https://abcdefgh23.spywake.me/';
    const code = 'AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AA';
    let version = 1;
    await page.route('**/v0/remote-access', (route) => route.fulfill({ json: {
      enabled: true, url, version, certificate: 'pending', cleanup_pending: false,
    } }));
    await page.route('**/v0/remote-access/recovery-code', (route) => {
      expect(route.request().headers()['if-match']).toBe('"1"');
      version = 2;
      return route.fulfill({ headers: { 'X-Resource-Version': '2' }, json: { code } });
    });
    await page.goto(`${fixture.origin}/settings/server`);
    await page.getByRole('button', { name: 'Make New Code…' }).click();
    await dialog(page, 'rotate-name-code').getByRole('button', { name: 'Make New Code', exact: true }).click();
    const shown = row(page, 'spywake-recovery-code');
    await expect(shown).toContainText(code);
    const newer = page.waitForResponse(async (response) =>
      response.url().endsWith('/v0/remote-access') && (await response.json()).version === 3);
    version = 3;
    await newer;
    await expect(shown).toHaveCount(0);
  } finally {
    await fixture.close();
  }
});

test('moves an existing name, explains a refused code and displays each new code once', async ({ context, page }) => {
  const fixture = await RecorderFixture.start(0);
  try {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([await fixture.sessionCookie()]);
    const url = 'https://abcdefgh23.spywake.me:8443/';
    const entered = 'AAAA-AAAA-AAAA-AAAA-AAAA-AAAA-AA';
    const issued = 'BBBB-BBBB-BBBB-BBBB-BBBB-BBBB-BA';
    const rotated = 'CCCC-CCCC-CCCC-CCCC-CCCC-CCCC-CA';
    const first = 'DDDD-DDDD-DDDD-DDDD-DDDD-DDDD-DA';
    let enabled = false;
    let pending = false;
    let attempts = 0;
    let claims = 0;
    const status = () => ({
      enabled, version: enabled ? 2 : 1, url: enabled ? url : null,
      certificate: enabled ? 'pending' : 'disabled', expires_us: null,
      lan_addresses_reported: null, cleanup_pending: false, unavailable_reason: null,
      recovery_code_pending: pending, can_rebind: !enabled,
    });
    await page.route('**/v0/remote-access', async (route) => {
      if (route.request().method() === 'PUT') {
        enabled = pending = true;
      }
      await route.fulfill({ json: status() });
    });
    await page.route('**/v0/remote-access/rebind', async (route) => {
      expect(route.request().method()).toBe('POST');
      expect(route.request().headers()['if-match']).toBe('"1"');
      expect(route.request().postDataJSON()).toEqual({ name: url, code: entered });
      attempts += 1;
      if (attempts === 1) {
        await route.fulfill({ status: 422, json: { code: 'invalid_value', message: 'That recovery code does not match this name.' } });
      } else if (attempts === 2) {
        await route.fulfill({ status: 429, headers: { 'Retry-After': '120' }, json: { code: 'rate_limited', message: 'rate limited' } });
      } else {
        enabled = true;
        await route.fulfill({ json: { status: status(), code: issued } });
      }
    });
    await page.route('**/v0/remote-access/recovery-code', async (route) => {
      expect(route.request().method()).toBe('POST');
      const { replace } = route.request().postDataJSON();
      expect(replace || pending).toBe(true);
      if (!replace && ++claims === 1) {
        await route.fulfill({ status: 503, json: { code: 'unavailable', message: 'Try to show the code again.' } });
        return;
      }
      pending = false;
      await route.fulfill({ json: { code: replace ? rotated : first } });
    });

    await page.goto(`${fixture.origin}/settings/server`);
    const existing = page.getByRole('button', { name: 'Use an existing name' });
    await expect(existing).toBeVisible();
    await existing.click();
    const sheet = dialog(page, 'rebind-name');
    await sheet.getByLabel('Name or HTTPS address').fill(url);
    await sheet.getByLabel('Recovery code').fill(entered);
    const submit = sheet.getByRole('button', { name: 'Use Name', exact: true });
    await submit.click();
    await expect(sheet.getByRole('alert')).toHaveText('That recovery code does not match this name.');
    await submit.click();
    await expect(sheet.getByRole('alert')).toHaveText(/Try again in 2 minutes/);
    await submit.click();
    await expect(sheet).toHaveCount(0);
    await expect(row(page, 'spywake-address')).toContainText(url);
    const code = row(page, 'spywake-recovery-code');
    await expect(code).toContainText(issued);
    await expect(code.getByRole('button', { name: 'Copy' })).toBeVisible();
    await code.getByRole('button', { name: 'Done' }).click();
    await expect(code).toHaveCount(0);
    await page.reload();
    await expect(row(page, 'spywake-address')).toContainText(url);
    await expect(code).toHaveCount(0);
    await page.getByRole('button', { name: 'Make New Code…' }).click();
    await dialog(page, 'rotate-name-code').getByRole('button', { name: 'Make New Code', exact: true }).click();
    await expect(code).toContainText(rotated);

    enabled = false;
    await page.reload();
    await page.getByRole('switch', { name: 'Use a spywake.me name' }).click();
    const show = page.getByRole('button', { name: 'Show Recovery Code' });
    await expect(show).toBeVisible();
    expect(claims).toBe(0);
    await show.click();
    await expect(row(page, 'spywake-name')).toContainText('Try to show the code again.');
    await show.click();
    await expect(code).toContainText(first);
    await page.reload();
    await expect(row(page, 'spywake-address')).toContainText(url);
    await expect(code).toHaveCount(0);
  } finally {
    await fixture.close();
  }
});

test.describe('settings: server, this device and account', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    fixture = await RecorderFixture.start(2, 'h264', false, false, false, { analysis: true });
    admin = await fixture.sessionCookie();
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }, cookie = admin) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([cookie]);
    await page.setViewportSize(size);
    // No camera picture is asked for on these pages; nothing would be drawn if one were.
    await page.routeWebSocket(/\/v0\/media/, () => {});
  }

  test('About, Health and Set on the server’s computer, in words from the server', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/server`);
    const server = settingsPage(page, 'server');
    await expect(page.getByRole('heading', { level: 1, name: 'Server' })).toBeVisible();
    const info = (await fixture.api<Info>('GET', '/info')).value;
    await expect(server.locator('[data-server-version]')).toHaveText(/^Spywake \d+\.\d+/);
    await expect(server.locator('[data-server-address]')).toHaveText(fixture.origin);
    const remote = page.getByRole('switch', { name: 'Use a spywake.me name' });
    await expect(remote).toBeDisabled();
    await expect(row(page, "spywake-name")).toContainText("No usable LAN address on the default IPv4 route matches this server’s listen address.");
    await expect(remote).not.toBeChecked();
    await expect(server.locator('[data-server-time-zone]')).toHaveText(info.timezone);
    await expect(row(page, 'time-zone')).toContainText('The server’s time zone. Every time in Spywake is shown in it.');
    await expect(server.locator('[data-server-running-for]')).toHaveText(/minute|Less than a minute|hour/, { timeout: 15_000 });
    // Health: each row with a dot and words, Running and Ready while all is well, with no link.
    await expect(server.locator('[data-health]')).toHaveCount(4);
    await expect(server.locator('[data-health="recording"]')).toHaveText('Running', { timeout: 20_000 });
    // Just after the server starts its drives' first looks may not be in yet: the next samples have them.
    await expect(server.locator('[data-health="storage"]')).toHaveText('Available', { timeout: 20_000 });
    await expect(server.locator('[data-health="index"]')).toHaveText('Ready');
    await expect(server.locator('[data-health="detection"]')).toHaveText(/Running|Starting|Waiting/);
    await expect(server.locator('[data-health-link]')).toHaveCount(0);
    // Set on the server's Mac: each with its command, and with server.settings its value.
    expect(await server.locator('[data-on-mac]').evaluateAll((rows) => rows.map((each) => each.getAttribute('data-on-mac'))))
      .toEqual(['listen', 'origin', 'data-folder', 'segment-length', 'footage-cap']);
    await expect(row(page, 'listen').locator('[data-on-mac-value]')).toHaveText(new URL(fixture.origin).host);
    await expect(row(page, 'origin').locator('[data-on-mac-value]')).toHaveText(fixture.origin);
    await expect(row(page, 'segment-length')).toContainText('Takes effect when the server starts.');
    await expect(row(page, 'listen').locator('[data-copy-command]')).toHaveAttribute('data-copy-command', 'spywake run --listen <address:port>');
    // Search finds the new rows.
    await page.getByRole('searchbox', { name: 'Search settings' }).fill('backup');
    await expect(page.locator('[data-search-hit]')).toHaveCount(1);
    await page.keyboard.press('Enter');
    await expect(row(page, 'settings-file')).toHaveAttribute('data-found', '');
    check('about and health');
  });

  test('a problem says so and links to its page: a footage location away', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/server`);
    await expect(page.locator('[data-health="storage"]')).toHaveText('Available', { timeout: 20_000 });
    await fixture.footageAway(true);
    try {
      await expect(page.locator('[data-health="storage"]')).toHaveText('Partly available', { timeout: 30_000 });
      await expect(page.locator('[data-health="storage"]')).toHaveAttribute('data-health-tone', 'slow');
      await expect(row(page, 'health-storage')).toContainText('“Synthetic footage” isn’t connected');
      await page.locator('[data-health-link="storage"]').click();
      await expect(page).toHaveURL(`${fixture.origin}/settings/storage`);
    } finally {
      await fixture.footageAway(false);
    }
    check('storage away');
  });

  test('Restart asks first, says Restarting… until /status shows a newer start, and says plainly when none comes', async ({ context, page }) => {
    test.setTimeout(150_000);
    await open(context, page);
    const check = await watch(page);
    await page.clock.install();
    await page.goto(`${fixture.origin}/settings/server`);
    const recording = page.locator('[data-health="recording"]');
    await expect(recording).toHaveText('Running', { timeout: 20_000 });
    // Every camera sending: the start the restart is measured against.
    await expect.poll(async () => (await fixture.api<Status>('GET', '/status')).value.cameras.every((camera) =>
      camera.value.streams.main.state === 'live'), { timeout: 30_000 }).toBe(true);

    // Cancel sends nothing.
    const actions: string[] = [];
    page.on('request', (request) => { if (request.url().includes('/v0/recorder/actions')) actions.push(request.postData() ?? ''); });
    await page.locator('[data-restart]').click();
    await expect(dialog(page, 'restart')).toContainText('Nothing already recorded is lost.');
    await dialog(page, 'restart').getByRole('button', { name: 'Cancel' }).click();
    expect(actions).toEqual([]);

    // The server's /status held at a sample from before the restart: no newer start comes, and after the wait the
    // row says so, with Check Again.
    const frozen = (await fixture.api<Status>('GET', '/status')).value;
    await page.route('**/v0/status', (route) => route.fulfill({ json: frozen }));
    await page.locator('[data-restart]').click();
    // Restarting… shows before the reply: the wait is measured once the receipt has come.
    const receipt = page.waitForResponse((response) => response.url().includes('/v0/recorder/actions'));
    await dialog(page, 'restart').getByRole('button', { name: 'Restart' }).click();
    await expect(dialog(page, 'restart')).toHaveCount(0);
    await expect(recording).toHaveText('Restarting…');
    await expect(page.locator('[data-restart]')).toBeDisabled();
    expect((await receipt).ok()).toBe(true);
    await expect.poll(() => actions.length).toBe(1);
    expect(JSON.parse(actions[0])).toEqual({ action: 'restart' });
    await page.clock.fastForward(31_000);
    await expect(row(page, 'health-recording')).toContainText('The server took the restart, but recording hasn’t been seen starting again yet.');
    await expect(recording).not.toHaveText('Restarting…');

    // The real /status again: Check Again watches, and the newer start shows.
    await page.unroute('**/v0/status');
    await row(page, 'health-recording').getByRole('button', { name: 'Check Again' }).click();
    await expect(row(page, 'health-recording')).toContainText('Recording started again.', { timeout: 30_000 });
    await expect(recording).toHaveText('Running');
    // Once only: Check Again sends nothing.
    expect(actions).toHaveLength(1);
    check('restart');
  });

  test('Restart sends one action: a second confirm while the first reply is held does nothing', async ({ context, page }) => {
    test.setTimeout(120_000);
    await open(context, page);
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/server`);
    const recording = page.locator('[data-health="recording"]');
    await expect(recording).toHaveText('Running', { timeout: 20_000 });
    const keys: string[] = [];
    let held: Route | null = null;
    await page.route('**/v0/recorder/actions', (route) => {
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      held = route;
    });
    await page.locator('[data-restart]').click();
    await dialog(page, 'restart').getByRole('button', { name: 'Restart' }).click();
    await expect.poll(() => keys.length).toBe(1);
    // Busy from the moment it was confirmed, while the reply is still out.
    await expect(recording).toHaveText('Restarting…');
    await expect(page.locator('[data-restart]')).toBeDisabled();
    // A second confirm is tried anyway.
    await page.locator('[data-restart]').click({ force: true });
    if (await dialog(page, 'restart').count()) await dialog(page, 'restart').getByRole('button', { name: 'Restart' }).click();
    await expect(dialog(page, 'restart')).toHaveCount(0);
    await page.waitForTimeout(500);
    expect(keys).toHaveLength(1);
    await held!.continue();
    await page.unroute('**/v0/recorder/actions');
    await expect(row(page, 'health-recording')).toContainText(/Recording started again\.|hasn’t been seen starting again/, { timeout: 45_000 });
    expect(keys).toHaveLength(1);
    check('restart once');
  });

  test('a refused Check Again keeps the doubt: no Check Again, and Restart… asks again with a new key', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/status of 409/, /Failed to load resource/]);
    await page.goto(`${fixture.origin}/settings/server`);
    await expect(page.locator('[data-health="recording"]')).toHaveText('Running', { timeout: 20_000 });
    const keys: string[] = [];
    // Nothing reaches the server: two lost answers, then a refused replay.
    await page.route('**/v0/recorder/actions', async (route) => {
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      if (keys.length === 3) await route.fulfill({ status: 409, json: { code: 'idempotency_mismatch', message: 'This key was used for a different request.' } });
      else await route.abort('connectionreset');
    });
    await page.locator('[data-restart]').click();
    await dialog(page, 'restart').getByRole('button', { name: 'Restart' }).click();
    const line = row(page, 'health-recording');
    await expect(line).toContainText('No answer from the server, so it isn’t known whether recording restarted.');
    expect(keys).toHaveLength(2);
    await line.getByRole('button', { name: 'Check Again' }).click();
    await expect(line).toContainText('It isn’t known whether recording restarted: the server couldn’t confirm the earlier request.');
    await expect(line).not.toContainText('didn’t restart');
    await expect(line.getByRole('button', { name: 'Check Again' })).toHaveCount(0);
    expect(new Set(keys).size).toBe(1);
    // Restart… asks for a fresh confirmation, and a new action has a new key.
    await page.locator('[data-restart]').click();
    await dialog(page, 'restart').getByRole('button', { name: 'Restart' }).click();
    // Its answer is lost too, so it is sent once more with its own key, then says so.
    await expect(line).toContainText('No answer from the server, so it isn’t known whether recording restarted.');
    expect(keys).toHaveLength(5);
    expect(keys[3]).not.toBe(keys[0]);
    expect(keys[4]).toBe(keys[3]);
    await page.unroute('**/v0/recorder/actions');
    check('refused replay');
  });

  test('Export asks for the schema the server exports, and names the file by the server’s day', async ({ context, page, browserName }) => {
    await open(context, page);
    const check = await watch(page);
    const asked: string[] = [];
    page.on('request', (request) => { if (new URL(request.url()).pathname === '/v0/configuration') asked.push(new URL(request.url()).search); });
    await page.goto(`${fixture.origin}/settings/server`);
    await expect(row(page, 'settings-file').locator('[data-backup-schema]')).toHaveText(/^Exports schema 2: /);
    await expect(row(page, 'settings-file').locator('[data-backup-help]')).toContainText('Cameras and their states and order');
    const [download] = await Promise.all([page.waitForEvent('download'), page.locator('[data-export]').click()]);
    expect(download.suggestedFilename()).toMatch(/^spywake-settings-\d{4}-\d{2}-\d{2}\.toml$/);
    if (browserName === 'chromium') {
      const path = await download.path();
      const { readFile } = await import('node:fs/promises');
      expect(await readFile(path, 'utf8')).toMatch(/^schema_version = 2$/m);
    }
    expect(asked).toEqual(['?schema=2']);
    check('export');
  });

  test('Import shows the server’s preview first: a blocker leaves Replace Settings unavailable; a file that changes nothing says so', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/the server responded with a status of 400/]);
    await page.goto(`${fixture.origin}/settings/server`);
    await expect(page.locator('[data-import]')).toBeEnabled();
    const writes: string[] = [];
    page.on('request', (request) => { if (request.method() === 'PUT') writes.push(new URL(request.url()).pathname); });
    const { text } = await exported(page);

    // The same file: nothing changes.
    await pick(page, 'settings-same.toml', text);
    const sheet = dialog(page, 'import');
    await expect(sheet).toBeVisible();
    await expect(sheet.getByRole('heading')).toHaveText('Import “settings-same.toml”?');
    await expect(sheet.locator('[data-import-change="nothing"]')).toContainText('This file has the server’s settings as they are now.');
    await sheet.getByRole('button', { name: 'Cancel' }).click();

    // A file without Camera 2: the server's blocker, in its words, and Replace Settings unavailable.
    const [, B] = fixture.cameras;
    await pick(page, 'settings-without.toml', withoutCamera(text, B.id));
    await expect(sheet.locator('[data-import-blocker]')).toHaveCount(1);
    await expect(sheet.locator('[data-import-blocker]')).toContainText(`“${B.name}”: `);
    await expect(sheet.locator('[data-confirm]')).toBeDisabled();
    // A blocked file never says it matches the server.
    await expect(sheet).not.toContainText('as they are now');
    await expect(sheet.locator('[data-import-change="nothing"]')).toHaveCount(0);
    await sheet.locator('[data-confirm]').click({ force: true });
    await sheet.getByRole('button', { name: 'Cancel' }).click();
    expect(writes).toEqual([]);

    // Not a settings file: said in fixed words under the row, with no sheet.
    await pick(page, 'notes.toml', 'this is = = not toml');
    await expect(row(page, 'settings-file')).toContainText('This isn’t a settings file this server can read.');
    await expect(sheet).toHaveCount(0);
    check('import preview');
  });

  test('Replace Settings after the settings moved: the 412 makes a fresh preview, then it imports', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/the server responded with a status of 412/]);
    await page.goto(`${fixture.origin}/settings/server`);
    const { text } = await exported(page);
    const [A] = fixture.cameras;
    const renamed = text.replace(`name = "${A.name}"`, 'name = "Front porch"');
    await pick(page, 'settings-rename.toml', renamed);
    const sheet = dialog(page, 'import');
    await expect(sheet.locator('[data-import-change="cameras"]')).toContainText('name');
    // Another device changes the settings meanwhile.
    await fixture.rename(1, 'Camera 2 moved');
    const sent: { method: string; path: string; status: number }[] = [];
    page.on('response', (response) => {
      const url = new URL(response.url());
      if (url.pathname === '/v0/configuration' || url.pathname === '/v0/config/import-preview') sent.push({ method: response.request().method(), path: url.pathname, status: response.status() });
    });
    await sheet.locator('[data-confirm]').click();
    await expect(sheet.locator('[data-import-again]')).toBeVisible();
    expect(sent.map((each) => `${each.method} ${each.status}`)).toEqual(['PUT 412', 'GET 200', 'POST 200']);
    // The fresh preview has the other device's change too: the file puts Camera 2's name back.
    await expect(sheet.locator('[data-import-change="cameras"]')).toContainText('Camera 2');
    await sheet.locator('[data-confirm]').click();
    await expect(sheet).toHaveCount(0);
    await expect(row(page, 'settings-file')).toContainText('Imported “settings-rename.toml”.');
    await expect.poll(async () => (await fixture.api<{ items: { value: { name: string } }[] }>('GET', '/catalog')).value.items.map((each) => each.value.name).sort())
      .toEqual(['Camera 2', 'Front porch']);
    // Back as it was.
    await pick(page, 'settings-back.toml', text);
    await sheet.locator('[data-confirm]').click();
    await expect(sheet).toHaveCount(0);
    check('412');
  });

  test('a slow preview: the sheet says the server is checking, and one answered after 40 s is shown', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page);
    await page.clock.install();
    await page.goto(`${fixture.origin}/settings/server`);
    const { text } = await exported(page);
    let held: Route | null = null;
    let posts = 0;
    await page.route('**/v0/config/import-preview', (route) => {
      posts++;
      held = route;
    });
    await pick(page, 'settings-slow.toml', text);
    const sheet = dialog(page, 'import');
    await expect(sheet.locator('[data-import-checking]')).toContainText('The server is checking the file');
    await expect(sheet.locator('[data-confirm]')).toBeDisabled();
    await expect.poll(() => held !== null).toBe(true);
    // The estimate takes 40 s: the sheet keeps waiting, and asks nothing more meanwhile.
    await page.clock.fastForward(40_000);
    await expect(sheet.locator('[data-import-checking]')).toBeVisible();
    expect(posts).toBe(1);
    await held!.continue();
    await expect(sheet.locator('[data-import-change="nothing"]')).toBeVisible();
    await expect(sheet.locator('[data-import-checking]')).toHaveCount(0);
    expect(posts).toBe(1);
    await sheet.getByRole('button', { name: 'Cancel' }).click();
    await expect(sheet).toHaveCount(0);
    await expect(row(page, 'settings-file')).not.toContainText('isn’t known');
    check('slow preview');
  });

  test('Replace Settings with no answer: it isn’t known whether the file was imported until Check Again’s fresh preview', async ({ context, page }) => {
    await open(context, page);
    const check = await watch(page, [/\/v0\/configuration/]);
    await page.clock.install();
    await page.goto(`${fixture.origin}/settings/server`);
    const { text } = await exported(page);
    const [A] = fixture.cameras;
    await pick(page, 'settings-unanswered.toml', text.replace(`name = "${A.name}"`, 'name = "Front porch"'));
    const sheet = dialog(page, 'import');
    await expect(sheet.locator('[data-import-change="cameras"]')).toContainText('name');
    // The server holds the import past the client's wait, then commits it.
    let held: Route | null = null;
    let puts = 0;
    await page.route('**/v0/configuration', (route) => {
      if (route.request().method() !== 'PUT') return route.continue();
      puts++;
      held = route;
    });
    await sheet.locator('[data-confirm]').click();
    await expect.poll(() => held !== null).toBe(true);
    await page.clock.fastForward(11_000);
    await expect(sheet.locator('[data-import-outcome]')).toContainText('it isn’t known whether “settings-unanswered.toml” was imported');
    await expect(sheet).not.toContainText('nothing was imported');
    await expect(sheet.locator('[data-confirm]')).toBeDisabled();
    const committed = await held!.fetch();
    expect(committed.status()).toBe(200);
    await held!.fulfill({ response: committed }).catch(() => {});
    await page.unroute('**/v0/configuration');
    await expect.poll(async () => (await fixture.api<{ items: { value: { name: string } }[] }>('GET', '/catalog')).value.items.map((each) => each.value.name).sort())
      .toEqual(['Camera 2', 'Front porch']);
    // Check Again: a fresh preview against the server now. While it is out, the sheet never says nothing has changed.
    let preview: Route | null = null;
    await page.route('**/v0/config/import-preview', (route) => { preview = route; });
    await sheet.getByRole('button', { name: 'Check Again' }).click();
    await expect.poll(() => preview !== null).toBe(true);
    await expect(sheet.locator('[data-import-checking]')).toBeVisible();
    await expect(sheet).not.toContainText('Nothing has changed');
    await preview!.continue();
    await page.unroute('**/v0/config/import-preview');
    // The file went in, so it matches the server's settings now: Done, not Replace Settings, so no needless PUT.
    await expect(sheet.locator('[data-import-rechecked]')).toHaveText('The server checked the file against its settings now.');
    await expect(sheet.locator('[data-import-change="nothing"]')).toBeVisible();
    await expect(sheet).not.toContainText('Nothing has changed');
    await expect(sheet.locator('[data-confirm]')).toHaveCount(0);
    await sheet.getByRole('button', { name: 'Done' }).click();
    await expect(sheet).toHaveCount(0);
    await expect(row(page, 'settings-file')).toContainText('“settings-unanswered.toml” matches the server’s settings now.');
    expect(puts).toBe(1);
    // Back as it was.
    await pick(page, 'settings-back.toml', text);
    await sheet.locator('[data-confirm]').click();
    await expect(sheet).toHaveCount(0);
    check('unanswered import');
  });

  test.describe('passwords', () => {
    test('after an import, one sheet asks for each new login’s password, each saved on its own with its own outcome', async ({ context, page }) => {
      await open(context, page);
      const check = await watch(page, [/the server responded with a status of 422/]);
      await page.goto(`${fixture.origin}/settings/server`);
      const { text } = await exported(page);
      const [A] = fixture.cameras;
      const barn = { id: randomUUID(), name: 'Barn login' };
      const shed = { id: randomUUID(), name: 'Shed login' };
      await pick(page, 'settings-logins.toml', withLogins(text, A.id, [barn, shed]));
      const sheet = dialog(page, 'import');
      await expect(sheet.locator(`[data-import-password="${barn.id}"]`)).toContainText(`New on this server. ${A.name} can’t connect until its password is entered.`);
      await expect(sheet.locator(`[data-import-password="${shed.id}"]`)).toContainText('No camera uses it yet.');

      // Every request that carries a password, and where it went.
      const secret = `pw-${randomUUID()}`;
      const other = `pw-${randomUUID()}`;
      const carried: string[] = [];
      page.on('request', (request) => {
        const body = request.postData() ?? '';
        if (request.url().includes(secret) || request.url().includes(other) || body.includes(secret) || body.includes(other)) carried.push(`${request.method()} ${new URL(request.url()).pathname}`);
      });
      const logged: string[] = [];
      page.on('console', (message) => logged.push(message.text()));
      // Shed's update is refused by the server: its line says so, and Barn's is saved apart from it.
      await page.route(`**/v0/credentials/${shed.id}`, (route) => (route.request().method() === 'PUT'
        // A reply that repeats what it was sent: the sheet says fixed words, never the server's.
        ? route.fulfill({ status: 422, json: { code: 'invalid_value', message: `The password ${JSON.parse(route.request().postData() ?? '{}').password ?? ''} is too long.` } })
        : route.continue()));

      await sheet.locator('[data-confirm]').click();
      const passwords = dialog(page, 'passwords');
      await expect(passwords).toBeVisible();
      await expect(passwords.locator('[data-password-login]')).toHaveCount(2);
      await passwords.locator(`[data-password-field="${shed.id}"]`).fill(other);
      await passwords.locator(`[data-password-save="${shed.id}"]`).click();
      await expect(passwords.locator(`[data-password-login="${shed.id}"]`)).toContainText('The server didn’t accept this password.');
      await expect(passwords.locator(`[data-password-login="${shed.id}"]`)).not.toContainText('too long');
      await passwords.locator(`[data-password-field="${barn.id}"]`).fill(secret);
      await passwords.locator(`[data-password-save="${barn.id}"]`).click();
      await expect(passwords.locator(`[data-password-login="${barn.id}"]`)).toContainText('Saved.');
      await expect(passwords.locator(`[data-password-field="${barn.id}"]`)).toHaveValue('');
      // Shed's outcome is still its own.
      await expect(passwords.locator(`[data-password-login="${shed.id}"]`)).toContainText('didn’t accept');
      // The open sheet holds neither password in its HTML.
      const shown = await passwords.evaluate((sheet) => sheet.outerHTML);
      expect(shown).not.toContain(secret);
      expect(shown).not.toContain(other);
      await passwords.getByRole('button', { name: 'Done' }).click();
      await expect(passwords).toHaveCount(0);

      expect(carried).toEqual([`PUT /v0/credentials/${shed.id}`, `PUT /v0/credentials/${barn.id}`]);
      const kept = await page.evaluate(() => JSON.stringify({ local: { ...localStorage }, session: { ...sessionStorage }, url: location.href, html: document.documentElement.outerHTML }));
      expect(kept).not.toContain(secret);
      expect(kept).not.toContain(other);
      expect(logged.join('\n')).not.toContain(secret);
      const login = await fixture.api<{ value: { name: string; username: string } }>('GET', `/credentials/${barn.id}`);
      expect(JSON.stringify(login.value)).not.toContain(secret);

      // Back as it was.
      await page.unroute(`**/v0/credentials/${shed.id}`);
      await pick(page, 'settings-back.toml', text);
      await dialog(page, 'import').locator('[data-confirm]').click();
      await expect(dialog(page, 'import')).toHaveCount(0);
      check('passwords');
    });

    test('a password goes with the user name the person saw: a change before Save or during it clears the field', async ({ context, page }) => {
      await open(context, page);
      const check = await watch(page, [/the server responded with a status of 412/]);
      // What the event socket brings, so the test knows when this page has seen another device's change.
      const frames: string[] = [];
      page.on('websocket', (socket) => socket.on('framereceived', (frame) => { if (typeof frame.payload === 'string') frames.push(frame.payload); }));
      await page.goto(`${fixture.origin}/settings/server`);
      const { text } = await exported(page);
      const [A] = fixture.cameras;
      const gate = { id: randomUUID(), name: 'Gate login' };
      await pick(page, 'settings-gate.toml', withLogins(text, A.id, [gate]));
      await dialog(page, 'import').locator('[data-confirm]').click();
      const passwords = dialog(page, 'passwords');
      const login = passwords.locator(`[data-password-login="${gate.id}"]`);
      await expect(login).toContainText('User name fixture.');
      // The row is bound to its login once its read is in.
      await expect(passwords.locator(`[data-password-field="${gate.id}"]`)).toBeEnabled();
      const puts: { username: string; status: number }[] = [];
      page.on('response', (response) => {
        const request = response.request();
        if (request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/credentials/${gate.id}`) {
          puts.push({ username: JSON.parse(request.postData() ?? '{}').username, status: response.status() });
        }
      });
      /** Another device changes the login's user name. */
      const rename = async (username: string) => {
        const current = await fixture.api<{ value: { name: string } }>('GET', `/credentials/${gate.id}`);
        await fixture.api('PUT', `/credentials/${gate.id}`, { name: gate.name, username }, { 'If-Match': current.etag ?? '*' });
      };

      // Before Save: this page has the new user name, so the typed password is cleared and nothing is sent.
      await rename('gatekeeper');
      await expect.poll(() => frames.some((frame) => frame.includes('gatekeeper'))).toBe(true);
      await passwords.locator(`[data-password-field="${gate.id}"]`).fill('first-try');
      await passwords.locator(`[data-password-save="${gate.id}"]`).click();
      await expect(login).toContainText('User name gatekeeper.');
      await expect(login).toContainText('its user name is now gatekeeper');
      await expect(passwords.locator(`[data-password-field="${gate.id}"]`)).toHaveValue('');
      expect(puts).toEqual([]);

      // During the PUT: the server refuses it (412), and the same happens.
      let once = true;
      await page.route(`**/v0/credentials/${gate.id}`, async (route) => {
        if (route.request().method() === 'PUT' && once) {
          once = false;
          await rename('gatekeeper-2');
        }
        await route.continue();
      });
      await passwords.locator(`[data-password-field="${gate.id}"]`).fill('second-try');
      await passwords.locator(`[data-password-save="${gate.id}"]`).click();
      await expect(login).toContainText('User name gatekeeper-2.');
      await expect(login).toContainText('its user name is now gatekeeper-2');
      await expect(passwords.locator(`[data-password-field="${gate.id}"]`)).toHaveValue('');
      expect(puts).toEqual([{ username: 'gatekeeper', status: 412 }]);

      // Typed again for the user name shown, it is saved with that user name.
      await passwords.locator(`[data-password-field="${gate.id}"]`).fill('third-try');
      await passwords.locator(`[data-password-save="${gate.id}"]`).click();
      await expect(login).toContainText('Saved.');
      expect(puts).toEqual([{ username: 'gatekeeper', status: 412 }, { username: 'gatekeeper-2', status: 200 }]);
      await passwords.getByRole('button', { name: 'Done' }).click();
      await page.unroute(`**/v0/credentials/${gate.id}`);

      // Back as it was.
      await pick(page, 'settings-back.toml', text);
      await dialog(page, 'import').locator('[data-confirm]').click();
      await expect(dialog(page, 'import')).toHaveCount(0);
      check('password user name');
    });

    test('a row is bound to its login before entry: another device’s save at the same user name clears the field, and a second Save works', async ({ context, page }) => {
      await open(context, page);
      const check = await watch(page);
      const frames: string[] = [];
      page.on('websocket', (socket) => socket.on('framereceived', (frame) => { if (typeof frame.payload === 'string') frames.push(frame.payload); }));
      await page.goto(`${fixture.origin}/settings/server`);
      const { text } = await exported(page);
      const [A] = fixture.cameras;
      const yard = { id: randomUUID(), name: 'Yard login' };
      // The row's read when the sheet opens is held: until it is in, the field is unavailable.
      let read: Route | null = null;
      await page.route(`**/v0/credentials/${yard.id}`, (route) => {
        if (route.request().method() === 'GET' && !read) read = route;
        else void route.continue();
      });
      const puts: number[] = [];
      page.on('response', (response) => {
        const request = response.request();
        if (request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/credentials/${yard.id}`) puts.push(response.status());
      });
      await pick(page, 'settings-yard.toml', withLogins(text, A.id, [yard]));
      await dialog(page, 'import').locator('[data-confirm]').click();
      const passwords = dialog(page, 'passwords');
      const login = passwords.locator(`[data-password-login="${yard.id}"]`);
      const field = passwords.locator(`[data-password-field="${yard.id}"]`);
      await expect(login).toContainText('User name fixture.');
      await expect.poll(() => read !== null).toBe(true);
      await expect(field).toBeDisabled();
      await read!.continue();
      await expect(field).toBeEnabled();

      // Another device saves a password for the same user name: only the version moves.
      const seen = frames.length;
      const current = await fixture.api<{ value: { name: string } }>('GET', `/credentials/${yard.id}`);
      await fixture.api('PUT', `/credentials/${yard.id}`, { name: yard.name, username: 'fixture', password: 'from-another-device' }, { 'If-Match': current.etag ?? '*' });
      await expect.poll(() => frames.slice(seen).some((frame) => frame.includes(yard.id))).toBe(true);
      await field.fill('first-try');
      await passwords.locator(`[data-password-save="${yard.id}"]`).click();
      await expect(login).toContainText('This login changed on another device');
      await expect(field).toHaveValue('');
      await page.waitForTimeout(300);
      expect(puts).toEqual([]);

      // Typed again, it is saved; and a second intentional Save goes too, against the version the first one made.
      await field.fill('second-try');
      await passwords.locator(`[data-password-save="${yard.id}"]`).click();
      await expect(login).toContainText('Saved.');
      expect(puts).toEqual([200]);
      await field.fill('third-try');
      await passwords.locator(`[data-password-save="${yard.id}"]`).click();
      await expect.poll(() => puts).toEqual([200, 200]);
      await expect(login).toContainText('Saved.');
      await expect(login).not.toContainText('changed on another device');
      await passwords.getByRole('button', { name: 'Done' }).click();
      await page.unroute(`**/v0/credentials/${yard.id}`);

      // Back as it was.
      await pick(page, 'settings-back.toml', text);
      await dialog(page, 'import').locator('[data-confirm]').click();
      await expect(dialog(page, 'import')).toHaveCount(0);
      check('password bound');
    });

  });

  test('This device: each setting round trips while the server isn’t answering, Reset to Fit All included', async ({ context, page }) => {
    await open(context, page);
    let blocked = false;
    const sockets: { close: () => Promise<void> }[] = [];
    await page.routeWebSocket(/\/v0\/events/, (ws) => {
      if (blocked) {
        ws.close();
        return;
      }
      sockets.push(ws);
      ws.connectToServer();
    });
    const check = await watch(page, [/\/v0\/events/]);
    await page.goto(`${fixture.origin}/settings/device`);
    const device = settingsPage(page, 'device');
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    // A layout of this browser's for this server and person: 2 columns, the first camera 2×2 and framed.
    const [A] = fixture.cameras;
    const info = (await fixture.api<Info>('GET', '/info')).value;
    const me = await page.evaluate(async () => (await (await fetch('/v0/session', { credentials: 'same-origin' })).json()) as { user_id: string });
    const key = `sw.grid.${info.id}.${me.user_id}`;
    await page.evaluate(([at, id]) => localStorage.setItem(at, JSON.stringify({ v: 2, pictures: 'fill', cols: 2, order: [id], spans: { [id]: [2, 2] }, frames: { [id]: [0.2, 0.4] } })), [key, A.id]);
    await page.reload();
    await expect(row(page, 'grid-layout')).toContainText(`Yours on this server, on this device: 2 columns · ${A.name} 2×2 · 1 tile framed. Set with Arrange on the grid.`);

    // The server goes away: the controls here all keep working, with no banner.
    const writes: string[] = [];
    page.on('request', (request) => { if (request.method() !== 'GET') writes.push(`${request.method()} ${new URL(request.url()).pathname}`); });
    blocked = true;
    for (const ws of sockets) await ws.close();
    await link(page, 'server').click();
    await expect(banner(page)).toBeVisible({ timeout: 15_000 });
    await link(page, 'device').click();
    await expect(banner(page)).toHaveCount(0);

    const stored = (name: string) => page.evaluate((at) => localStorage.getItem(at), name);
    const flip = async (name: string, storageKey: string) => {
      const control = device.getByRole('switch', { name, exact: true });
      const was = await control.isChecked();
      await control.click();
      await expect(control).toBeChecked({ checked: !was });
      return { control, was, storageKey };
    };
    const activity = await flip('Activity on camera tiles', 'sw.device.tileActivity');
    expect(await stored('sw.device.tileActivity')).toBe(String(!activity.was));
    const readout = await flip('Performance figures', 'sw.grid.readout');
    expect(await stored('sw.grid.readout')).toBe(readout.was ? '0' : '1');
    const boxes = await flip('Show boxes', 'sw.device.boxes');
    expect(await stored('sw.device.boxes')).toBe(String(!boxes.was));
    const snapshots = await flip('Include boxes in snapshots', 'sw.device.snapshotBoxes');
    expect(await stored('sw.device.snapshotBoxes')).toBe(String(!snapshots.was));
    const vehicles = device.locator('[data-setting="boxesVehicles"]');
    await vehicles.click();
    await expect(vehicles).toHaveAttribute('aria-pressed', 'false');
    expect(await stored('sw.device.boxesVehicles')).toBe('false');
    await device.getByRole('radio', { name: 'Picture soonest' }).check();
    expect(await stored('sw.device.liveHold')).toBe('"soonest"');
    await expect(row(page, 'live-picture')).toContainText('as long as boxes take to arrive, about 0.2 s');
    await device.locator('[data-grid-reset]').click();
    await expect(row(page, 'grid-layout')).toContainText('Fit All, in the camera order.');
    await expect(device.locator('[data-grid-reset]')).toBeDisabled();
    const record = await stored(key);
    expect(record === null || JSON.parse(record).cols === undefined).toBe(true);

    // Away and back: each control shows what was stored, read again from this browser.
    await link(page, 'server').click();
    await link(page, 'device').click();
    await expect(device.getByRole('switch', { name: 'Activity on camera tiles', exact: true })).toBeChecked({ checked: !activity.was });
    await expect(device.getByRole('switch', { name: 'Performance figures', exact: true })).toBeChecked({ checked: !readout.was });
    await expect(device.getByRole('switch', { name: 'Show boxes', exact: true })).toBeChecked({ checked: !boxes.was });
    await expect(device.getByRole('switch', { name: 'Include boxes in snapshots', exact: true })).toBeChecked({ checked: !snapshots.was });
    await expect(vehicles).toHaveAttribute('aria-pressed', 'false');
    await expect(device.getByRole('radio', { name: 'Picture soonest' })).toBeChecked();
    expect(writes).toEqual([]);

    // Back as they were, and the server back.
    for (const each of [activity, readout, boxes, snapshots]) await each.control.click();
    await vehicles.click();
    await device.getByRole('radio', { name: 'Boxes exact' }).check();
    blocked = false;
    await link(page, 'server').click();
    await expect(banner(page)).toHaveCount(0, { timeout: 20_000 });
    check('device offline');
  });

  test('a viewer sees This device and Account: only the cameras granted, their devices with Sign Out on the others', async ({ browser }) => {
    const id = randomUUID();
    const [A, B] = fixture.cameras;
    await fixture.user(id, { role: 'viewer', name: 'Sam', grants: [{ camera_id: A.id, live: true, playback: false }] });
    const viewer = await fixture.sessionCookie(id);
    const second = await fixture.sessionCookie(id);
    void second;
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    const page = await context.newPage();
    try {
      await open(context, page, undefined, viewer);
      const check = await watch(page);
      await page.goto(`${fixture.origin}/settings/account`);
      await expect(page.getByRole('heading', { level: 1, name: 'Account' })).toBeVisible();
      expect(await links(page).evaluateAll((items) => items.map((item) => item.getAttribute('data-settings-link')))).toEqual(['device', 'account']);
      const account = settingsPage(page, 'account');
      await expect(account.locator('[data-grant]')).toHaveCount(1);
      await expect(account.locator(`[data-grant="${A.id}"] th`)).toHaveText(A.name);
      await expect(account.locator(`[data-grant="${A.id}"] [data-grant-live]`)).toHaveAttribute('data-grant-live', 'true');
      await expect(account.locator(`[data-grant="${A.id}"] [data-grant-playback]`)).toHaveAttribute('data-grant-playback', 'false');
      await expect(account.locator(`[data-grant="${B.id}"]`)).toHaveCount(0);
      await expect(account.locator('[data-server-address]')).toHaveText(fixture.origin);
      // Their devices: this one marked, the other with Sign Out, which asks first and signs it out.
      const devices = account.locator('[data-settings-row^="device-"]');
      await expect(devices).toHaveCount(2);
      await expect(account.locator('[data-this-device]')).toHaveCount(1);
      await account.locator('[data-sign-out]').click();
      await dialog(page, 'sign-out').getByRole('button', { name: 'Sign Out' }).click();
      await expect(devices).toHaveCount(1, { timeout: 15_000 });
      // This device has no Server rows, and Boxes says an admin sets the rest.
      await link(page, 'device').click();
      await expect(settingsPage(page, 'device').locator('[data-settings-row="sign-out"] [data-role="viewer"]')).toHaveText('Viewer');
      await expect(page.locator('[data-boxes-rest]')).toContainText('set by an admin for everyone');
      // A viewer following an admin's link lands on This device.
      await page.goto(`${fixture.origin}/settings/server`);
      await expect(page).toHaveURL(`${fixture.origin}/settings/device`);
      check('viewer');
    } finally {
      await context.close();
    }
  });

  test('Sign Out on This device asks first, and signs this browser out', async ({ browser }) => {
    const cookie = await fixture.sessionCookie();
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    const page = await context.newPage();
    try {
      await open(context, page, undefined, cookie);
      await page.goto(`${fixture.origin}/settings/device`);
      await expect(row(page, 'sign-out')).toContainText('Signed in as');
      await row(page, 'sign-out').locator('[data-sign-out-here]').click();
      await dialog(page, 'sign-out-here').getByRole('button', { name: 'Cancel' }).click();
      await row(page, 'sign-out').locator('[data-sign-out-here]').click();
      const [logout] = await Promise.all([
        page.waitForResponse((response) => response.url().endsWith('/v0/logout')),
        dialog(page, 'sign-out-here').getByRole('button', { name: 'Sign Out' }).click(),
      ]);
      expect(logout.ok()).toBe(true);
      await expect(page.locator('[data-settings-page]')).toHaveCount(0, { timeout: 15_000 });
    } finally {
      await context.close();
    }
  });

  test('the phone layout: rows stack, nothing runs off the side, and the sheets come from the bottom', async ({ context, page }) => {
    await open(context, page, { width: 390, height: 844 });
    const check = await watch(page);
    await page.goto(`${fixture.origin}/settings/server`);
    await expect(page.getByRole('heading', { level: 1, name: 'Server' })).toBeVisible();
    await expect(page.locator('[data-health="recording"]')).toHaveText(/Running|Restarting…/, { timeout: 20_000 });
    const wide = () => page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    expect(await wide()).toBeLessThanOrEqual(0);
    await expect(page.getByRole('link', { name: 'Settings' }).first()).toBeVisible();
    for (const id of ['settings-file', 'data-folder', 'origin']) {
      const box = await row(page, id).boundingBox();
      expect(box && box.x >= 0 && box.x + box.width <= 390, id).toBe(true);
    }
    await page.locator('[data-restart]').click();
    const sheet = await dialog(page, 'restart').boundingBox();
    expect(sheet && Math.round(sheet.y + sheet.height)).toBe(844);
    await dialog(page, 'restart').getByRole('button', { name: 'Cancel' }).click();
    await page.goto(`${fixture.origin}/settings/device`);
    await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
    expect(await wide()).toBeLessThanOrEqual(0);
    check('phone');
  });

  test('long values fit on a phone, and the Recording row’s controls go under its title', async ({ context, page }) => {
    await open(context, page, { width: 320, height: 720 });
    const check = await watch(page);
    const longFolder = '/Volumes/Footage Archive 2026/Spywake server data kept here on purpose/with-a-folder-name-that-has-no-spaces-at-all-to-break';
    await page.route('**/v0/server-settings', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, json: { ...(await response.json()), data_directory: longFolder } });
    });
    // Some cameras not sending: the Recording row has its help, its status, the Cameras link and Restart.
    await page.route('**/v0/status', async (route) => {
      const response = await route.fetch();
      const body = await response.json() as Status;
      await route.fulfill({ response, json: { ...body, components: { ...body.components, recorder: 'running', ingest: 'degraded' } } });
    });
    await page.goto(`${fixture.origin}/settings/server`);
    await expect(page.locator('[data-on-mac="data-folder"] [data-on-mac-value]')).toHaveText(longFolder);
    await expect(page.locator('[data-health-link="recording"]')).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)).toBeLessThanOrEqual(0);
    const folder = page.locator('[data-on-mac="data-folder"]');
    const box = (await folder.boundingBox())!;
    const inside = async (selector: string) => {
      const each = (await folder.locator(selector).boundingBox())!;
      return each.x >= box.x - 0.5 && each.x + each.width <= box.x + box.width + 0.5;
    };
    expect(await inside('[data-on-mac-value]'), 'the value').toBe(true);
    expect(await inside('[data-copy-command]'), 'Copy Command').toBe(true);
    // Copy Command is whole: one line, nothing cut.
    expect(await folder.locator('[data-copy-command]').evaluate((button) => button.scrollWidth <= button.clientWidth && button.getClientRects().length === 1)).toBe(true);
    expect(await folder.locator('[data-copy-command]').textContent()).toBe('Copy Command');
    // The Recording row: its status, link and Restart go under the title and help rather than squeezing them.
    for (const width of [320, 390]) {
      await page.setViewportSize({ width, height: 720 });
      const recording = row(page, 'health-recording');
      const label = (await recording.locator('.label').first().boundingBox())!;
      const control = (await recording.locator('.control').first().boundingBox())!;
      expect(control.y, `${width} px`).toBeGreaterThanOrEqual(label.y + label.height - 1);
      expect(label.width, `${width} px`).toBeGreaterThan(200);
    }
    check('phone values');
  });

  test('screenshots', async ({ browser, browserName }) => {
    test.skip(!process.env.SW_SERVER_SETTINGS_SHOTS || browserName !== 'chromium', 'Only with SW_SERVER_SETTINGS_SHOTS=1, in Chrome.');
    test.setTimeout(240_000);
    const shots = join(root, 'web/test-results/shots/ui-sw11');
    await mkdir(shots, { recursive: true });
    const plainFolder = '/Library/Application Support/Spywake';
    const shoot = async (page: Page, name: string) => {
      await page.waitForTimeout(400);
      const shown = await page.evaluate(() => document.body.innerText + ' ' + [...document.querySelectorAll('input')].map((input) => input.value).join(' '));
      expect(shown).not.toContain('/Users/');
      await writeFile(join(shots, name), await page.screenshot());
    };
    /** A context whose pages say a plain data folder and a fixture time zone, never this machine's. */
    const made = async (size: { width: number; height: number }, cookie: Cookie, phone = false) => {
      const context = await browser.newContext({ ignoreHTTPSErrors: true, ...(phone ? { hasTouch: true, isMobile: true, deviceScaleFactor: 3 } : {}) });
      const page = await context.newPage();
      await open(context, page, size, cookie);
      // The fixture's folders are under this worktree, in the home folder: for the pictures only, the mirror's snapshot
      // and events give them a plain server's folder instead, as the Storage page's
      // screenshots do. Nothing is sent with them.
      const real = (await fixture.api<{ data_directory: string }>('GET', '/server-settings')).value.data_directory;
      const plain = (text: string) => text.split(JSON.stringify(real).slice(1, -1)).join(plainFolder);
      await page.route('**/v0/snapshot*', async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, body: plain(await response.text()) });
      });
      await page.routeWebSocket(/\/v0\/events/, (ws) => {
        const server = ws.connectToServer();
        server.onMessage((message) => ws.send(typeof message === 'string' ? plain(message) : message));
        ws.onMessage((message) => server.send(message));
      });
      await page.route('**/v0/server-settings', async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, json: { ...(await response.json()), data_directory: plainFolder } });
      });
      await page.route('**/v0/info', async (route) => {
        const response = await route.fetch();
        await route.fulfill({ response, json: { ...(await response.json()), timezone: 'America/Boise' } });
      });
      return { context, page };
    };

    const desk = await made({ width: 1440, height: 900 }, admin);
    try {
      const { page } = desk;
      await page.goto(`${fixture.origin}/settings/server`);
      await expect(page.locator('[data-health="recording"]')).toHaveText('Running', { timeout: 20_000 });
      // Just after the fixture starts its drives and cameras haven't had a first look yet: wait for them, as a server would.
      await expect(page.locator('[data-health="storage"]')).toHaveText('Available', { timeout: 30_000 });
      await expect(page.locator('[data-health="recording"]')).toHaveAttribute('data-health-tone', 'good', { timeout: 30_000 });
      await expect(page.locator('[data-on-mac-value]')).toHaveCount(5);
      await shoot(page, 'server-desktop.png');
      await page.locator('[data-settings-group="on-mac"]').scrollIntoViewIfNeeded();
      await shoot(page, 'server-desktop-lower.png');
      // The import preview with a blocker: a file without the second camera, and a new login.
      const { text } = await exported(page);
      const [A, B] = fixture.cameras;
      await pick(page, 'settings-17-dec.toml', withLogins(withoutCamera(text, B.id), A.id, [{ id: randomUUID(), name: 'Carport login' }]));
      await expect(dialog(page, 'import').locator('[data-import-blocker]')).toHaveCount(1);
      await shoot(page, 'import-blocked.png');
      await dialog(page, 'import').getByRole('button', { name: 'Cancel' }).click();
      // The password sheet: after importing a file with two new logins.
      const logins = [{ id: randomUUID(), name: 'Carport login' }, { id: randomUUID(), name: 'Spare login' }];
      await pick(page, 'settings-17-dec.toml', withLogins(text, A.id, logins));
      await dialog(page, 'import').locator('[data-confirm]').click();
      await expect(dialog(page, 'passwords')).toBeVisible();
      await dialog(page, 'passwords').locator(`[data-password-field="${logins[0].id}"]`).fill('example-only');
      await dialog(page, 'passwords').locator(`[data-password-save="${logins[0].id}"]`).click();
      await expect(dialog(page, 'passwords').locator(`[data-password-login="${logins[0].id}"]`)).toContainText('Saved.');
      await shoot(page, 'passwords.png');
      await dialog(page, 'passwords').getByRole('button', { name: 'Done' }).click();
      await pick(page, 'settings-back.toml', text);
      await dialog(page, 'import').locator('[data-confirm]').click();
      await expect(dialog(page, 'import')).toHaveCount(0);
      await page.goto(`${fixture.origin}/settings/device`);
      await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
      await shoot(page, 'device-desktop.png');
    } finally {
      await desk.context.close();
    }

    const phone = await made({ width: 390, height: 844 }, admin, true);
    try {
      const { page } = phone;
      await page.goto(`${fixture.origin}/settings/server`);
      await expect(page.locator('[data-health="recording"]')).toHaveText('Running', { timeout: 20_000 });
      await shoot(page, 'server-phone.png');
      await page.goto(`${fixture.origin}/settings/device`);
      await expect(page.getByRole('heading', { level: 1, name: 'This device' })).toBeVisible();
      await shoot(page, 'device-phone.png');
    } finally {
      await phone.context.close();
    }

    const id = randomUUID();
    const [A] = fixture.cameras;
    await fixture.user(id, { role: 'viewer', name: 'Sam', grants: [{ camera_id: A.id, live: true, playback: false }] });
    const viewer = await made({ width: 1440, height: 900 }, await fixture.sessionCookie(id));
    try {
      const { page } = viewer;
      await page.goto(`${fixture.origin}/settings/account`);
      await expect(page.locator('[data-grant]')).toHaveCount(1);
      await shoot(page, 'viewer-account.png');
    } finally {
      await viewer.context.close();
    }
  });
});

// Types the spec leans on.
const _user: Pick<Item_for_User, 'id'> = { id: '' };
void _user;
