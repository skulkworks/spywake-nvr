import { readFileSync } from 'node:fs';
import { expect, test, type BrowserContext, type Cookie, type Page } from '@playwright/test';
import type { Invitation, IssuedToken, Item_for_User, Item_for_Viewing, Page_for_Item_for_PrincipalToken, User } from '../../src/lib/sw/api';
import { NO_ADMIN_DEVICE } from '../../src/ui/settings/people';
import { QUIET } from '../../src/ui/settings/qr';
import { decodeQr } from '../qr-decode';
import { RecorderFixture, useLoopbackApp } from './fixture';

// Settings → People, in Chrome and WebKit, against the fixture
// server: each person, the People count, a person's grants saved box by box and read back from the server, the last
// admin refusal, Sign In a New Device with a QR code that decodes to the invitation's payload, a lost pairing answer
// offering Make Another, a key's one-time secret and Revoke, adding and removing a person, and signing out a device.
// Also: a lost answer then 429 on both sheets, lost-key recovery never offering an older key, work ending
// with its page, a name's baseline taken on focus, a grant conflict's button, Remove Person… bound to its figures, focus
// on For, and the warning when no admin is left with a device.
// Every context goes through useLoopbackApp first, so nothing outside 127.0.0.1 is contacted. Nothing here saves or
// opens a picture of a camera.

/** The API's fixture invitation: the only payload a screenshot's QR code may hold. */
const fixtureInvitation = JSON.parse(readFileSync(new URL('../../../crates/sw-api/fixtures/invitation.json', import.meta.url), 'utf8')) as Invitation;

const settingsPage = (page: Page, id: string) => page.locator(`[data-settings-page="${id}"]`);
const link = (page: Page, id: string) => page.locator(`nav[data-settings-nav] a[data-settings-link="${id}"]`);

/** The QR code's modules back from the sheet's SVG path (`qrPath`: one rectangle per run, offset by the quiet zone). */
async function qrFrom(page: Page): Promise<boolean[][]> {
  const svg = page.locator('[data-pairing-qr]');
  const size = Number(await svg.getAttribute('data-pairing-qr'));
  const d = (await svg.locator('path').getAttribute('d')) ?? '';
  const matrix = Array.from({ length: size }, () => new Array<boolean>(size).fill(false));
  for (const [, x, y, w] of d.matchAll(/M(\d+) (\d+)h(\d+)v1h-\d+z/g)) {
    for (let i = 0; i < Number(w); i++) matrix[Number(y) - QUIET][Number(x) - QUIET + i] = true;
  }
  return matrix;
}

test.describe('settings: people, devices and keys', () => {
  test.describe.configure({ mode: 'serial' });
  let fixture: RecorderFixture;
  let admin: Cookie;
  let adminId: string;
  const samId = crypto.randomUUID();

  test.beforeAll(async () => {
    test.setTimeout(300_000);
    fixture = await RecorderFixture.start(2, 'h264');
    admin = await fixture.sessionCookie();
    adminId = (await fixture.api<{ user_id: string }>('GET', '/session')).value.user_id;
    const [A] = fixture.cameras.map((camera) => camera.id);
    await fixture.user(samId, { name: 'Sam', role: 'viewer', grants: [{ camera_id: A, live: true, playback: true }] });
    // Sam's tablet, signed in with a bearer key outside any browser.
    const code = (await fixture.api<Invitation>('POST', '/pairings', { user_id: samId })).value.payload.code;
    await fixture.api<IssuedToken>('POST', '/pairings/redeem', { code, name: 'Kitchen iPad', delivery: 'bearer' }, {}, false);
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  async function open(context: BrowserContext, page: Page, size = { width: 1440, height: 900 }) {
    await useLoopbackApp(context, fixture.origin);
    await context.addCookies([admin]);
    await page.setViewportSize(size);
  }

  const user = async (id: string) => (await fixture.api<Item_for_User>('GET', '/users/' + id)).value;

  test('People: each person with their role and what they can see, the count, devices with This device, and keys', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people`);
    await expect(page.getByRole('heading', { level: 1, name: 'People' })).toBeVisible();
    const people = settingsPage(page, 'people').locator('[data-settings-group="people"] [data-settings-row^="person-"]');
    await expect(people).toHaveCount(2);
    await expect(link(page, 'people').locator('[data-attention-count]')).toHaveText('2');
    // The admin first, with everything; Sam with one camera live and in recordings.
    await expect(people.nth(0).locator('[data-role="admin"]')).toBeVisible();
    await expect(people.nth(0)).toContainText('Every camera, live and recordings, and all settings');
    await expect(people.nth(1)).toContainText('Sam');
    await expect(people.nth(1)).toContainText(`Live: ${fixture.cameras[0].name} · Recordings: ${fixture.cameras[0].name} · 1 device`);
    const devices = settingsPage(page, 'people').locator('[data-settings-group="devices"] [data-settings-row^="device-"]');
    await expect(devices.first().locator('[data-this-device]')).toHaveText('This device');
    await expect(devices.filter({ hasText: 'Kitchen iPad' })).toContainText('Sam · added');
    await expect(settingsPage(page, 'people').locator('[data-no-keys]')).toBeVisible();

    // Another admin adds someone: the list and the count follow the mirror.
    const other = crypto.randomUUID();
    await fixture.user(other, { name: 'Hall tablet', role: 'viewer', grants: [] });
    await expect(people).toHaveCount(3);
    await expect(link(page, 'people').locator('[data-attention-count]')).toHaveText('3');
    await expect(people.filter({ hasText: 'Hall tablet' })).toContainText('No cameras yet · no devices');
    await fixture.api('DELETE', '/users/' + other, undefined, { 'If-Match': '"1"' });
    await expect(people).toHaveCount(2);

    // Search finds the section's rows.
    await page.getByRole('searchbox', { name: 'Search settings' }).fill('qr');
    await page.locator('[data-search-hit]').first().click();
    await expect(page.locator('[data-settings-row="sign-in-device"]')).toBeFocused();
  });

  test('a column\'s own box ticks or clears every camera in it, and is half-ticked when some are', async ({ context, page }) => {
    await open(context, page);
    const ids = fixture.cameras.map((camera) => camera.id);
    const before: User = (await fixture.api<Item_for_User>('GET', '/users/' + samId)).value.value;
    await page.goto(`${fixture.origin}/settings/people/${samId}`);
    await expect(page.getByRole('heading', { level: 1, name: 'Sam' })).toBeVisible();
    const all = page.locator('[data-grant-all="live"]');
    const grants = async () => (await user(samId)).value.grants;
    const live = async () => ids.map((id) => grants().then((list) => list.find((grant) => grant.camera_id === id)?.live ?? false));
    await expect(all).toHaveJSProperty('indeterminate', true);
    await all.check();
    for (const id of ids) await expect(page.locator(`[data-grant-row="${id}"] [data-grant="live"]`)).toBeChecked();
    await expect.poll(async () => Promise.all(await live())).toEqual(ids.map(() => true));
    await expect(all).toHaveJSProperty('indeterminate', false);
    await all.uncheck();
    await expect.poll(async () => Promise.all(await live())).toEqual(ids.map(() => false));
    // Recordings kept what it had: only the live column changed.
    expect((await grants()).find((grant) => grant.camera_id === ids[0])?.playback).toBe(true);
    // Sam back as the later tests expect.
    const after = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    await fixture.user(samId, { ...after.value.value, grants: before.grants }, after.etag);
    await expect(page.locator(`[data-grant-row="${ids[0]}"] [data-grant="live"]`)).toBeChecked();
  });

  test('grants round trip: each box saves at once, the server has it, and a change elsewhere shows in place', async ({ context, page }) => {
    await open(context, page);
    const [A, B] = fixture.cameras.map((camera) => camera.id);
    await page.goto(`${fixture.origin}/settings/people`);
    await settingsPage(page, 'people').locator(`[data-settings-row="person-${samId}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people/${samId}`);
    await expect(page.getByRole('heading', { level: 1, name: 'Sam' })).toBeVisible();
    const box = (camera: string, which: 'live' | 'playback') => page.locator(`[data-grant-row="${camera}"] [data-grant="${which}"]`);
    await expect(box(A, 'live')).toBeChecked();
    await expect(box(A, 'playback')).toBeChecked();
    await expect(box(B, 'live')).not.toBeChecked();

    // The whole cell is the box's target: a tap at its corner ticks it.
    await page.locator(`[data-grant-row="${B}"] td.box`).first().click({ position: { x: 4, y: 4 } });
    await expect(box(B, 'live')).toBeChecked();
    await expect.poll(async () => (await user(samId)).value.grants.find((grant) => grant.camera_id === B)).toEqual({ camera_id: B, live: true, playback: false });
    await box(A, 'playback').uncheck();
    await expect.poll(async () => (await user(samId)).value.grants.find((grant) => grant.camera_id === A)).toEqual({ camera_id: A, live: true, playback: false });
    await expect(page.locator('[data-grant-line]')).toHaveCount(0);

    // Another admin gives Sam B's recordings: the box follows without a reload.
    const current = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    const value: User = current.value.value;
    await fixture.user(samId, { ...value, grants: value.grants.map((grant) => (grant.camera_id === B ? { ...grant, playback: true } : grant)) }, current.etag);
    await expect(box(B, 'playback')).toBeChecked();
    // A rename saves on Return.
    await page.locator('[data-person-name]').fill('Sam R');
    await page.locator('[data-person-name]').press('Enter');
    await expect.poll(async () => (await user(samId)).value.name).toBe('Sam R');
    await expect(page.getByRole('heading', { level: 1, name: 'Sam R' })).toBeVisible();
  });

  test('the last admin can’t stop being one: the server refuses, and the row says why', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people/${adminId}`);
    await expect(page.locator('[data-role-option="admin"]')).toHaveAttribute('aria-checked', 'true');
    await page.locator('[data-role-option="viewer"]').click();
    // Making yourself a viewer asks first.
    const sheet = page.locator('[data-settings-dialog="demote-myself"]');
    await expect(sheet).toContainText('Make yourself a viewer?');
    await sheet.locator('[data-confirm]').click();
    await expect(page.locator('[data-settings-row="person-role"] [data-row-line="bad"]')).toHaveText('Someone has to stay an admin of this server.');
    await expect(page.locator('[data-role-option="admin"]')).toHaveAttribute('aria-checked', 'true');
    expect((await user(adminId)).value.role).toBe('admin');
  });

  test('no admin left with a device: demoting yourself warns when the only other admin has none', async ({ context, page }) => {
    await open(context, page);
    const ann = crypto.randomUUID();
    await fixture.user(ann, { name: 'Ann', role: 'admin', grants: [] });
    await page.goto(`${fixture.origin}/settings/people/${adminId}`);
    await page.locator('[data-role-option="viewer"]').click();
    const sheet = page.locator('[data-settings-dialog="demote-myself"]');
    await expect(sheet.locator('[data-no-admin-device]')).toHaveText(NO_ADMIN_DEVICE);
    await sheet.getByRole('button', { name: 'Cancel' }).click();
    // Removing Ann leaves this admin, with this browser: no warning.
    await page.goto(`${fixture.origin}/settings/people/${ann}`);
    await page.locator('[data-remove-person]').click();
    const remove = page.locator('[data-settings-dialog="remove-person"]');
    await expect(remove.locator('[data-remove-words]')).toBeVisible();
    await expect(remove.locator('[data-no-admin-device]')).toHaveCount(0);
    await remove.getByRole('button', { name: 'Cancel' }).click();
    await fixture.api('DELETE', '/users/' + ann, undefined, { 'If-Match': '"1"' });
    expect((await user(adminId)).value.role).toBe('admin');
  });

  test('a name edit starts when the field gains focus: a rename elsewhere then leaving it untouched writes nothing; typing gives the conflict line', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people/${samId}`);
    const field = page.locator('[data-person-name]');
    await expect(field).toHaveValue(/^Sam/);
    const puts: string[] = [];
    page.on('request', (request) => {
      if (request.method() === 'PUT' && new URL(request.url()).pathname === `/v0/users/${samId}`) puts.push(request.postData() ?? '');
    });
    const renameElsewhere = async (name: string) => {
      const current = await fixture.api<Item_for_User>('GET', '/users/' + samId);
      await fixture.user(samId, { ...current.value.value, name }, current.etag);
      await expect(page.getByRole('heading', { level: 1, name })).toBeVisible();
    };
    await field.focus();
    await renameElsewhere('Sam Remote');
    await field.blur();
    await expect(field).toHaveValue('Sam Remote');
    await page.waitForTimeout(500);
    expect(puts).toEqual([]);
    expect((await user(samId)).value.name).toBe('Sam Remote');

    // Typed while a rename arrived: not made, and the line says so; the other rename stays.
    await field.focus();
    await renameElsewhere('Sam Away');
    await field.fill('Sammy');
    await field.press('Enter');
    await expect(page.locator('[data-settings-row="person-name"] [data-row-line]')).toContainText('Changed on another device a moment ago, to “Sam Away”, so your change to “Sammy” wasn’t made.');
    expect((await user(samId)).value.name).toBe('Sam Away');
    await renameElsewhere('Sam');
  });

  test('a grant conflict’s button names the exact change and what it leaves, and does that', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const name = fixture.cameras[0].name;
    const current = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    await fixture.user(samId, { ...current.value.value, grants: [{ camera_id: A, live: true, playback: true }] }, current.etag);
    await page.goto(`${fixture.origin}/settings/people/${samId}`);
    const box = (which: 'live' | 'playback') => page.locator(`[data-grant-row="${A}"] [data-grant="${which}"]`);
    await expect(box('live')).toBeChecked();
    await expect(box('playback')).toBeChecked();
    // Another admin clears Live just as this page clears Recordings.
    let first = true;
    await page.route(`**/v0/users/${samId}`, async (route) => {
      if (route.request().method() !== 'PUT' || !first) return route.fallback();
      first = false;
      const now = await fixture.api<Item_for_User>('GET', '/users/' + samId);
      await fixture.user(samId, { ...now.value.value, grants: [{ camera_id: A, live: false, playback: true }] }, now.etag);
      return route.fallback();
    });
    await box('playback').uncheck();
    const line = page.locator(`[data-grant-line="${A}"]`);
    await expect(line).toContainText(`Changed on another device a moment ago, to recordings only, so your change wasn’t made. If you still turn off Recordings, ${name} will have: no access.`);
    await expect(box('live')).not.toBeChecked();
    await expect(box('playback')).toBeChecked();
    await line.getByRole('button', { name: `Turn off Recordings for ${name}` }).click();
    await expect.poll(async () => (await user(samId)).value.grants.find((grant) => grant.camera_id === A) ?? null).toBeNull();
    await expect(box('playback')).not.toBeChecked();
    await page.unroute(`**/v0/users/${samId}`);
  });

  test('a grant queued behind a name change saves after leaving; a list sheet closes on going to a person', async ({ context, page }) => {
    await open(context, page);
    const [A, B] = fixture.cameras.map((camera) => camera.id);
    const current = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    await fixture.user(samId, { ...current.value.value, grants: [{ camera_id: A, live: true, playback: true }, { camera_id: B, live: true, playback: false }] }, current.etag);
    await page.goto(`${fixture.origin}/settings/people/${samId}`);
    const box = (camera: string, which: 'live' | 'playback') => page.locator(`[data-grant-row="${camera}"] [data-grant="${which}"]`);
    await expect(box(B, 'live')).toBeChecked();
    const puts: string[] = [];
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    await page.route(`**/v0/users/${samId}`, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      puts.push(route.request().postData() ?? '');
      if (puts.length === 1) await held;
      await route.fallback().catch(() => undefined);
    });
    await page.locator('[data-person-name]').fill('Sam away');
    await page.locator('[data-person-name]').press('Enter');
    await expect.poll(() => puts.length).toBe(1);
    await box(B, 'live').uncheck();
    await page.locator('[data-settings-back]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people`);
    release();
    await expect.poll(async () => (await user(samId)).value.grants.find((grant) => grant.camera_id === B) ?? null).toBeNull();
    expect(puts).toHaveLength(2);
    const saved = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    expect(saved.value.value.name).toBe('Sam away');
    await page.unroute(`**/v0/users/${samId}`);
    await fixture.user(samId, current.value.value, saved.etag);

    // A sheet opened on the list goes when Forward opens a person's page.
    await settingsPage(page, 'people').locator(`[data-settings-row="person-${samId}"]`).click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people/${samId}`);
    await page.goBack();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people`);
    await page.locator('[data-people-add]').click();
    await expect(page.locator('[data-settings-dialog="add-person"]')).toBeVisible();
    await page.goForward();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people/${samId}`);
    await expect(page.locator('[data-settings-dialog]')).toHaveCount(0);
  });

  test('Sign In a New Device: the QR code decodes to the invitation’s payload, with its code and time left', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people`);
    const answer = page.waitForResponse((response) => new URL(response.url()).pathname === '/v0/pairings');
    await page.locator('[data-people-pair]').click();
    const response = await answer;
    expect(response.status()).toBe(201);
    const issued = await response.json() as Invitation;
    const sheet = page.locator('[data-settings-dialog="pairing"]');
    await expect(sheet.locator('[data-pairing-qr]')).toBeVisible();
    const link = sheet.getByRole('link', { name: 'Open in the Spywake app' });
    const href = await link.getAttribute('href');
    const appLink = new URL(href ?? 'about:blank');
    expect(appLink.protocol).toBe('spywake:');
    expect(JSON.parse(appLink.searchParams.get('invitation') ?? 'null')).toEqual(issued.payload);
    const decoded = decodeQr(await qrFrom(page));
    expect(JSON.parse(decoded.text)).toEqual(issued.payload);
    expect(decoded.text).toBe(JSON.stringify(issued.payload));
    await expect(sheet.locator('[data-pairing-code]')).toHaveText(issued.payload.code.replace(/(.{4})(?=.)/g, '$1 '));
    await expect(sheet.locator('[data-pairing-origin]')).toHaveText(issued.payload.origin);
    await expect(sheet.locator('[data-pairing-left]')).toHaveText(/works once, for 4:[45]\d more/);
    await expect(sheet.locator('[data-pairing-for]')).toHaveValue(adminId);

    // Another person: another invitation, and its own QR code.
    const next = page.waitForResponse((reply) => new URL(reply.url()).pathname === '/v0/pairings');
    await sheet.locator('[data-pairing-for]').focus();
    await sheet.locator('[data-pairing-for]').selectOption(samId);
    const second = await (await next).json() as Invitation;
    expect(second.payload.code).not.toBe(issued.payload.code);
    await expect.poll(async () => JSON.parse(decodeQr(await qrFrom(page)).text)).toEqual(second.payload);
    // The focus stayed on For while the new code was made.
    await expect(sheet.locator('[data-pairing-for]')).toBeFocused();
    // Done drops it.
    await sheet.locator('[data-pairing-done]').click();
    await expect(sheet).toHaveCount(0);
    await expect(page.locator('[data-pairing-code]')).toHaveCount(0);
  });

  test('a lost pairing answer: the server made it, the answer never arrived, so Make Another', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people`);
    const keys: string[] = [];
    let lose = true;
    await page.route('**/v0/pairings', async (route) => {
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      if (!lose) return route.fallback();
      lose = false;
      // The server issues the invitation; its answer is then lost on the way back.
      const reached = await route.fetch();
      expect(reached.status()).toBe(201);
      await route.abort('connectionreset');
    });
    await page.locator('[data-people-pair]').click();
    const sheet = page.locator('[data-settings-dialog="pairing"]');
    await expect(sheet.locator('[data-pairing-state="lost"]')).toContainText('can’t be shown');
    await expect(sheet.locator('[data-pairing-qr]')).toHaveCount(0);
    // The repeat went with the same key and was told already_issued.
    expect(keys).toHaveLength(2);
    expect(keys[1]).toBe(keys[0]);
    await sheet.locator('[data-pairing-again]').click();
    await expect(sheet.locator('[data-pairing-qr]')).toBeVisible();
    expect(keys).toHaveLength(3);
    expect(keys[2]).not.toBe(keys[0]);
    await sheet.locator('[data-pairing-done]').click();
  });

  test('a lost pairing answer, then 429 to the repeat: unresolved; Check Again asks with the same key after the wait; Make Another says the earlier code may exist', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people`);
    const keys: string[] = [];
    await page.route('**/v0/pairings', async (route) => {
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      if (keys.length === 1) {
        expect((await route.fetch()).status()).toBe(201);
        return route.abort('connectionreset');
      }
      if (keys.length === 2) {
        return route.fulfill({ status: 429, headers: { 'Retry-After': '1' }, contentType: 'application/json',
          body: JSON.stringify({ code: 'rate_limited', message: 'Too many requests.' }) });
      }
      return route.fallback();
    });
    await page.locator('[data-people-pair]').click();
    const sheet = page.locator('[data-settings-dialog="pairing"]');
    await expect(sheet.locator('[data-pairing-state="unresolved"]')).toContainText('it isn’t known whether the code was made');
    await expect(sheet.locator('[data-pairing-another-note]')).toContainText('The earlier one may already exist');
    expect(keys).toHaveLength(2);
    expect(keys[1]).toBe(keys[0]);
    const check = sheet.locator('[data-pairing-check]');
    await expect(check).toBeDisabled();
    await expect(check).toHaveText(/Check Again in 1 s/);
    await expect(check).toBeEnabled({ timeout: 3_000 });
    await check.click();
    // The same key again: the server made it the first time, so it can't be shown.
    await expect(sheet.locator('[data-pairing-state="lost"]')).toContainText('can’t be shown');
    expect(keys).toEqual([keys[0], keys[0], keys[0]]);
    // Only Make Another uses a new key.
    await sheet.locator('[data-pairing-again]').click();
    await expect(sheet.locator('[data-pairing-qr]')).toBeVisible();
    expect(keys).toHaveLength(4);
    expect(keys[3]).not.toBe(keys[0]);
    await sheet.locator('[data-pairing-done]').click();
    await page.unroute('**/v0/pairings');
  });

  test('a new key: its secret once with Copy, then listed with its cameras; Revoke asks first', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    await page.goto(`${fixture.origin}/settings/people`);
    await page.locator('[data-key-new]').click();
    const sheet = page.locator('[data-settings-dialog="new-key"]');
    await expect(sheet.locator('[data-key-create]')).toBeDisabled();
    await sheet.locator('[data-key-name]').fill('Home Assistant');
    await sheet.locator(`[data-grant-row="${A}"] [data-grant="live"]`).check();
    await sheet.locator('[data-key-expires]').selectOption('90');
    await sheet.locator('[data-key-create]').click();
    await expect(sheet.locator('[data-key-secret]')).not.toBeEmpty();
    await expect(sheet).toContainText('this is the only time it’s shown');
    await sheet.getByRole('button', { name: 'Done' }).click();
    await expect(sheet).toHaveCount(0);
    const row = settingsPage(page, 'people').locator('[data-settings-group="keys"] [data-settings-row^="key-"]');
    await expect(row).toHaveCount(1);
    await expect(row).toContainText(`Home Assistant`);
    await expect(row).toContainText(`${fixture.cameras[0].name}: live · made `);
    await expect(row).toContainText('· expires ');
    // The secret is nowhere on the page any more.
    await expect(page.locator('[data-key-secret]')).toHaveCount(0);

    await row.getByRole('button', { name: 'Revoke Home Assistant' }).click();
    const confirm = page.locator('[data-settings-dialog="revoke-key"]');
    await expect(confirm).toContainText('Revoke Home Assistant?');
    await confirm.locator('[data-confirm]').click();
    await expect(row).toHaveCount(0);
  });

  test('a lost key answer, then 429: Check Again finds it made, and only that key is offered for revoking, never the same-named one made before', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    // A key with the same name, for the same person and cameras, made a moment before.
    const earlier = (await fixture.api<IssuedToken>('POST', '/keys', { user_id: adminId, name: 'Garage hub', grants: [{ camera_id: A, live: true, playback: false }] })).value.item.id;
    await page.goto(`${fixture.origin}/settings/people`);
    await expect(settingsPage(page, 'people').locator(`[data-settings-row="key-${earlier}"]`)).toBeVisible();
    const keys: string[] = [];
    await page.route('**/v0/keys', async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      if (keys.length === 1) {
        expect((await route.fetch()).status()).toBe(201);
        return route.abort('connectionreset');
      }
      if (keys.length === 2) {
        return route.fulfill({ status: 429, headers: { 'Retry-After': '1' }, contentType: 'application/json',
          body: JSON.stringify({ code: 'rate_limited', message: 'Too many requests.' }) });
      }
      return route.fallback();
    });
    await page.locator('[data-key-new]').click();
    const sheet = page.locator('[data-settings-dialog="new-key"]');
    await sheet.locator('[data-key-name]').fill('Garage hub');
    await sheet.locator(`[data-grant-row="${A}"] [data-grant="live"]`).check();
    await sheet.locator('[data-key-create]').click();
    await expect(sheet.locator('[data-key-unresolved]')).toContainText('it isn’t known whether the key was made');
    await expect(sheet.locator('[data-key-another-note]')).toHaveText('Make Another makes a new key. The earlier one may already exist; check Integration keys and revoke it if you don’t need it.');
    const check = sheet.locator('[data-key-check]');
    await expect(check).toBeEnabled({ timeout: 3_000 });
    await check.click();
    await expect(sheet.locator('[data-key-lost]')).toBeVisible();
    expect(keys).toEqual([keys[0], keys[0], keys[0]]);
    // Exactly the key this attempt made: never the earlier one.
    const orphans = sheet.locator('[data-key-orphan]');
    await expect(orphans).toHaveCount(1);
    expect(await orphans.getAttribute('data-key-orphan')).not.toBe(earlier);
    const made = (await orphans.getAttribute('data-key-orphan'))!;
    await expect(orphans).toContainText(/made \d+ \w+ at \d\d:\d\d:\d\d · never expires/);
    await orphans.getByRole('button', { name: 'Revoke Garage hub' }).click();
    const confirm = page.locator('[data-settings-dialog="revoke-orphan"]');
    await expect(confirm).toContainText(/Revoke Garage hub, created \d+ \w+ at \d\d:\d\d:\d\d\?/);
    // The time in the question follows the server's time format while it is open.
    const viewing = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...viewing.value.value, time_format: '12h' }, { 'If-Match': viewing.etag ?? '' });
    await expect(orphans).toContainText(/made \d+ \w+ at \d{1,2}:\d\d:\d\d\s[AP]M · /);
    await expect(confirm).toContainText(/Revoke Garage hub, created \d+ \w+ at \d{1,2}:\d\d:\d\d\s[AP]M\?/);
    const after = await fixture.api<Item_for_Viewing>('GET', '/viewing');
    await fixture.api('PUT', '/viewing', { ...after.value.value, time_format: '24h' }, { 'If-Match': after.etag ?? '' });
    await expect(confirm).toContainText(/ at \d\d:\d\d:\d\d\?/);
    await expect(confirm).toContainText('Anything using it stops working.');
    await confirm.locator('[data-confirm]').click();
    await expect(sheet.locator(`[data-key-orphan="${made}"][data-orphan-state="revoked"]`)).toContainText('Revoked.');
    const listed = (await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/keys')).value.items.map((item) => item.id);
    expect(listed).toContain(earlier);
    expect(listed).not.toContain(made);
    await sheet.getByRole('button', { name: 'Done' }).click();
    await page.unroute('**/v0/keys');
    await fixture.api('DELETE', '/keys/' + earlier);
  });

  test('Remove Person… is bound to the devices and keys it shows: a change while open, or one the server has just before sending, asks again', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const porch = crypto.randomUUID();
    await fixture.user(porch, { name: 'Porch', role: 'viewer', grants: [{ camera_id: A, live: true, playback: false }] });
    const issueKey = (name: string) => fixture.api<IssuedToken>('POST', '/keys', { user_id: porch, name, grants: [{ camera_id: A, live: true, playback: false }] });
    await page.goto(`${fixture.origin}/settings/people/${porch}`);
    await page.locator('[data-remove-person]').click();
    const confirm = page.locator('[data-settings-dialog="remove-person"]');
    const words = confirm.locator('[data-remove-words]');
    await expect(words).toHaveText('Porch can’t use this server any more.');
    // Another admin makes Porch a key while this is open: it asks again with the new figures.
    await issueKey('Porch camera');
    await expect(confirm.locator('[data-remove-refigured]')).toHaveText('Their devices or keys changed while this was open. Check what goes with them now.');
    await expect(words).toHaveText('Porch can’t use this server any more. Their key is revoked at once.');
    // Just before sending, the server has another key the page hasn't heard of yet: nothing is removed, and it asks again.
    const deletes: string[] = [];
    page.on('request', (request) => { if (request.method() === 'DELETE' && request.url().includes(porch)) deletes.push(request.url()); });
    let once = true;
    await page.route('**/v0/keys*', async (route) => {
      if (route.request().method() === 'GET' && once) {
        once = false;
        await issueKey('Porch tablet');
      }
      return route.fallback();
    });
    await confirm.locator('[data-confirm]').click();
    await expect(words).toHaveText('Porch can’t use this server any more. Their 2 keys are revoked at once.');
    expect(deletes).toEqual([]);
    await page.unroute('**/v0/keys*');
    await confirm.locator('[data-confirm]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people`);
    expect(deletes).toHaveLength(1);
    const listed = (await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/keys')).value.items.filter((item) => item.value.user_id === porch);
    expect(listed).toEqual([]);
  });

  test('add a person, then remove them; sign out another person’s device', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people`);
    await page.locator('[data-people-add]').click();
    const sheet = page.locator('[data-settings-dialog="add-person"]');
    await sheet.locator('[data-person-new-name]').fill('Hall tablet');
    await sheet.locator('[data-person-add]').click();
    await expect(page).toHaveURL(new RegExp(`${fixture.origin}/settings/people/[0-9a-f-]{36}$`));
    await expect(page.getByRole('heading', { level: 1, name: 'Hall tablet' })).toBeVisible();
    await expect(page.locator('[data-role-option="viewer"]')).toHaveAttribute('aria-checked', 'true');
    await page.locator('[data-remove-person]').click();
    const confirm = page.locator('[data-settings-dialog="remove-person"]');
    await expect(confirm.locator('[data-remove-words]')).toHaveText('Hall tablet can’t use this server any more.');
    await confirm.locator('[data-confirm]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people`);
    await expect(settingsPage(page, 'people').locator('[data-settings-group="people"]')).not.toContainText('Hall tablet');

    const tablet = settingsPage(page, 'people').locator('[data-settings-group="devices"] [data-settings-row^="device-"]').filter({ hasText: 'Kitchen iPad' });
    await tablet.getByRole('button', { name: 'Sign out Kitchen iPad' }).click();
    const signOut = page.locator('[data-settings-dialog="sign-out"]');
    await expect(signOut).toContainText('Sign out Kitchen iPad?');
    await signOut.locator('[data-confirm]').click();
    await expect(tablet).toHaveCount(0);
  });

  /** Holds the event socket's messages from the server until `release` (camera-states.spec's pattern). */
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

  /** A gate a route waits on: `release` opens it. */
  function gate() {
    let release!: () => void;
    const opened = new Promise<void>((done) => { release = done; });
    return { opened, release };
  }

  /** Lets the page run what a released answer starts: two macrotask turns in the page, after the answer arrived. */
  const settle = (page: Page) => page.evaluate(() => new Promise<void>((done) => setTimeout(() => setTimeout(done, 50), 50)));

  /** Every request the page makes that isn't a GET, as "METHOD /path". */
  function writes(page: Page) {
    const sent: string[] = [];
    page.on('request', (request) => { if (request.method() !== 'GET') sent.push(`${request.method()} ${new URL(request.url()).pathname}`); });
    return sent;
  }

  const keysOf = async (userId: string) => (await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/keys?limit=200')).value.items.filter((item) => item.value.user_id === userId);

  test('a lost key’s candidates come from the server: an identical key made just before, its event held until after the answer is lost, is never offered; a second match while Revoke is open stops it', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const mirror = await holdableMirror(page);
    await page.goto(`${fixture.origin}/settings/people`);
    await expect(page.locator('[data-key-new]')).toBeVisible();
    const issueKey = async () => (await fixture.api<IssuedToken>('POST', '/keys', { user_id: adminId, name: 'Shed hub', grants: [{ camera_id: A, live: true, playback: false }] })).value.item.id;
    // Another admin makes an identical key; this browser doesn't hear of it until after the attempt's answer is lost.
    mirror.hold();
    const earlier = await issueKey();
    let posts = 0;
    await page.route('**/v0/keys', async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      if (++posts === 1) {
        expect((await route.fetch()).status()).toBe(201);
        return route.abort('connectionreset');
      }
      return route.fallback();
    });
    await page.locator('[data-key-new]').click();
    const sheet = page.locator('[data-settings-dialog="new-key"]');
    await sheet.locator('[data-key-name]').fill('Shed hub');
    await sheet.locator(`[data-grant-row="${A}"] [data-grant="live"]`).check();
    await sheet.locator('[data-key-create]').click();
    await expect(sheet.locator('[data-key-lost]')).toBeVisible();
    expect(posts).toBe(2);
    mirror.release();
    const made = (await keysOf(adminId)).filter((key) => key.value.name === 'Shed hub' && key.id !== earlier).map((key) => key.id);
    expect(made).toHaveLength(1);
    await expect(settingsPage(page, 'people').locator(`[data-settings-row="key-${made[0]}"]`)).toBeAttached();
    await expect(settingsPage(page, 'people').locator(`[data-settings-row="key-${earlier}"]`)).toBeAttached();
    // Only the key this attempt made is offered: the earlier one was on the server before it was sent.
    const orphans = sheet.locator('[data-key-orphan]');
    await expect(orphans).toHaveCount(1);
    await expect(orphans).toHaveAttribute('data-key-orphan', made[0]);

    // Revoke asks first; another identical key appears while it is open: nothing is revoked, and the sheet says why.
    const sent = writes(page);
    await orphans.getByRole('button', { name: 'Revoke Shed hub' }).click();
    const confirm = page.locator('[data-settings-dialog="revoke-orphan"]');
    await expect(confirm).toBeVisible();
    const later = await issueKey();
    await expect(settingsPage(page, 'people').locator(`[data-settings-row="key-${later}"]`)).toBeAttached();
    await confirm.locator('[data-confirm]').click({ force: true });
    await expect(sheet.locator('[data-key-alike]')).toBeVisible();
    await expect(sheet.locator('[data-orphan-revoke]')).toHaveCount(0);
    await settle(page);
    expect(sent.filter((each) => each.startsWith('DELETE /v0/keys/'))).toEqual([]);
    expect((await keysOf(adminId)).map((key) => key.id)).toEqual(expect.arrayContaining([earlier, made[0], later]));
    await sheet.getByRole('button', { name: 'Done' }).click();
    await page.unroute('**/v0/keys');
    for (const id of [earlier, made[0], later]) await fixture.api('DELETE', '/keys/' + id);
  });

  test('when the keys can’t be read before sending, nothing is sent; Try Again', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    await page.goto(`${fixture.origin}/settings/people`);
    let refuse = true;
    const reads: string[] = [];
    await page.route('**/v0/keys*', async (route) => {
      if (route.request().method() !== 'GET') return route.fallback();
      reads.push(route.request().url());
      if (refuse) return route.fulfill({ status: 500, contentType: 'application/json', body: JSON.stringify({ code: 'internal', message: 'Not now.' }) });
      return route.fallback();
    });
    const sent = writes(page);
    await page.locator('[data-key-new]').click();
    const sheet = page.locator('[data-settings-dialog="new-key"]');
    await sheet.locator('[data-key-name]').fill('Porch light');
    await sheet.locator(`[data-grant-row="${A}"] [data-grant="live"]`).check();
    await sheet.locator('[data-key-create]').click();
    await expect(sheet.locator('[data-key-line]')).toContainText('Couldn’t read this person’s keys from the server, so the key wasn’t made.');
    expect(reads.length).toBeGreaterThan(0);
    expect(sent).toEqual([]);
    refuse = false;
    await expect(sheet.locator('[data-key-create]')).toHaveText('Try Again');
    await sheet.locator('[data-key-create]').click();
    await expect(sheet.locator('[data-key-secret]')).not.toBeEmpty();
    expect(sent).toEqual(['POST /v0/keys']);
    await sheet.getByRole('button', { name: 'Done' }).click();
    await page.unroute('**/v0/keys*');
    for (const key of (await keysOf(adminId)).filter((each) => each.value.name === 'Porch light')) await fixture.api('DELETE', '/keys/' + key.id);
  });

  test('Remove Person… checks at send time: zero keys confirmed, /keys empty, /devices held, a key arrives, /devices released: nothing is deleted and it asks again', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const gate1 = gate();
    const shed = crypto.randomUUID();
    await fixture.user(shed, { name: 'Shed', role: 'viewer', grants: [{ camera_id: A, live: true, playback: false }] });
    await page.goto(`${fixture.origin}/settings/people/${shed}`);
    await page.locator('[data-remove-person]').click();
    const confirm = page.locator('[data-settings-dialog="remove-person"]');
    const words = confirm.locator('[data-remove-words]');
    await expect(words).toHaveText('Shed can’t use this server any more.');
    await page.route('**/v0/devices*', async (route) => {
      if (route.request().method() !== 'GET') return route.fallback();
      await gate1.opened;
      return route.fallback();
    });
    const sent = writes(page);
    const keysRead = page.waitForResponse((response) => new URL(response.url()).pathname === '/v0/keys' && response.request().method() === 'GET');
    await confirm.locator('[data-confirm]').click();
    expect((await (await keysRead).json()).items.filter((item: { value: { user_id: string } }) => item.value.user_id === shed)).toEqual([]);
    // Another admin makes Shed a key; the mirror brings it while /devices is still out.
    await fixture.api<IssuedToken>('POST', '/keys', { user_id: shed, name: 'Shed sensor', grants: [{ camera_id: A, live: true, playback: false }] });
    await expect(words).toHaveText('Shed can’t use this server any more. Their key is revoked at once.');
    gate1.release();
    await expect(confirm.locator('[data-remove-refigured]')).toBeVisible();
    await expect(confirm.locator('[data-confirm]')).toBeEnabled();
    await settle(page);
    expect(sent).toEqual([]);
    expect((await user(shed)).value.name).toBe('Shed');
    await page.unroute('**/v0/devices*');
    await confirm.locator('[data-confirm]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people`);
    expect(sent).toEqual([`DELETE /v0/users/${shed}`]);
  });

  for (const ending of ['cancel', 'leave', 'sign-out'] as const) {
    const how = { cancel: 'the confirmation is cancelled', leave: 'the page is left', 'sign-out': 'this browser is signed out' }[ending];
    test(`a paged read held at its first page asks for no second page once ${how}`, async ({ browser }) => {
      const [A] = fixture.cameras.map((camera) => camera.id);
      const context = await browser.newContext({ ignoreHTTPSErrors: true });
      try {
        const page = await context.newPage();
        await useLoopbackApp(context, fixture.origin);
        // Signing out needs a browser of its own to revoke (redemption is limited to five a minute, so only that one).
        const before = new Set((await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/devices?limit=200')).value.items.map((item) => item.id));
        await context.addCookies([ending === 'sign-out' ? await fixture.sessionCookie(adminId) : admin]);
        const mine = (await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/devices?limit=200')).value.items.find((item) => !before.has(item.id));
        await page.setViewportSize({ width: 1440, height: 900 });
        const loft = crypto.randomUUID();
        await fixture.user(loft, { name: 'Loft', role: 'viewer', grants: [{ camera_id: A, live: true, playback: false }] });
        await page.goto(`${fixture.origin}/settings/people`);
        await settingsPage(page, 'people').locator(`[data-settings-row="person-${loft}"]`).click();
        await expect(page).toHaveURL(`${fixture.origin}/settings/people/${loft}`);
        await page.locator('[data-remove-person]').click();
        const confirm = page.locator('[data-settings-dialog="remove-person"]');
        await expect(confirm.locator('[data-remove-words]')).toBeVisible();
        const held = gate();
        let firstPages = 0;
        let laterPages = 0;
        let answered!: () => void;
        const firstAnswered = new Promise<void>((done) => { answered = done; });
        await page.route('**/v0/devices*', async (route) => {
          if (route.request().method() !== 'GET') return route.fallback();
          if (new URL(route.request().url()).searchParams.has('cursor')) {
            laterPages++;
            return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [], next_cursor: null }) });
          }
          firstPages++;
          await held.opened;
          await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ items: [], next_cursor: 'more' }) }).catch(() => undefined);
          answered();
        });
        // Signing out: /keys is held too, and let through once this browser is revoked, so its 401 ends the session
        // while the first page of /devices is still out.
        const keysHeld = gate();
        if (ending === 'sign-out') {
          await page.route('**/v0/keys*', async (route) => {
            if (route.request().method() !== 'GET') return route.fallback();
            await keysHeld.opened;
            return route.fallback();
          });
        }
        const sent = writes(page);
        await confirm.locator('[data-confirm]').click();
        await expect.poll(() => firstPages).toBe(1);
        if (ending === 'cancel') {
          await confirm.getByRole('button', { name: 'Cancel' }).click();
          await expect(confirm).toHaveCount(0);
        } else if (ending === 'leave') {
          await page.evaluate(() => history.back());
          await expect(page).not.toHaveURL(new RegExp(`/settings/people/${loft}$`));
        } else {
          await fixture.api('DELETE', '/devices/' + mine!.id);
          keysHeld.release();
          // The page stays behind the signed-out sheet, its work ended.
          await expect(page.getByRole('heading', { name: 'You’ve been signed out' })).toBeVisible();
        }
        held.release();
        await firstAnswered;
        await settle(page).catch(() => undefined);
        expect(laterPages, ending).toBe(0);
        expect(sent.filter((each) => each.startsWith('DELETE')), ending).toEqual([]);
        await fixture.api('DELETE', '/users/' + loft, undefined, { 'If-Match': '"1"' });
      } finally {
        await context.close();
      }
    });
  }

  test('Cancel with the DELETE queued behind a save sends nothing; closing and reopening during the read leaves the old attempt doing nothing', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const attic = crypto.randomUUID();
    await fixture.user(attic, { name: 'Attic', role: 'viewer', grants: [{ camera_id: A, live: true, playback: true }] });
    await page.goto(`${fixture.origin}/settings/people/${attic}`);
    const box = page.locator(`[data-grant-row="${A}"] [data-grant="playback"]`);
    await expect(box).toBeChecked();
    const sent = writes(page);
    // A grant save held on its way; Remove Person… confirmed behind it, then cancelled.
    const save = gate();
    await page.route(`**/v0/users/${attic}`, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      await save.opened;
      return route.fallback();
    });
    await box.uncheck();
    await expect.poll(() => sent.length).toBe(1);
    await page.locator('[data-remove-person]').click();
    const confirm = page.locator('[data-settings-dialog="remove-person"]');
    await confirm.locator('[data-confirm]').click();
    await confirm.getByRole('button', { name: 'Cancel' }).click();
    await expect(confirm).toHaveCount(0);
    save.release();
    await expect.poll(async () => (await user(attic)).value.grants).toEqual([{ camera_id: A, live: true, playback: false }]);
    await settle(page);
    expect(sent).toEqual([`PUT /v0/users/${attic}`]);
    await page.unroute(`**/v0/users/${attic}`);

    // The read held; Cancel and Remove Person… again: the first attempt's answer does nothing to the second.
    const read = gate();
    let answered!: () => void;
    const first = new Promise<void>((done) => { answered = done; });
    let reads = 0;
    await page.route('**/v0/devices*', async (route) => {
      if (route.request().method() !== 'GET') return route.fallback();
      if (++reads > 1) return route.fallback();
      await read.opened;
      await route.fallback();
      answered();
    });
    await page.locator('[data-remove-person]').click();
    await confirm.locator('[data-confirm]').click();
    await expect.poll(() => reads).toBe(1);
    await confirm.getByRole('button', { name: 'Cancel' }).click();
    await expect(confirm).toHaveCount(0);
    await page.locator('[data-remove-person]').click();
    await expect(confirm.locator('[data-remove-words]')).toHaveText('Attic can’t use this server any more.');
    read.release();
    await first;
    await settle(page);
    expect(sent).toEqual([`PUT /v0/users/${attic}`]);
    await expect(confirm).toBeVisible();
    await expect(confirm.locator('[data-confirm]')).toBeEnabled();
    await expect(confirm.locator('[data-remove-refigured]')).toHaveCount(0);
    await page.unroute('**/v0/devices*');
    await confirm.locator('[data-confirm]').click();
    await expect(page).toHaveURL(`${fixture.origin}/settings/people`);
    expect(sent).toEqual([`PUT /v0/users/${attic}`, `DELETE /v0/users/${attic}`]);
  });

  test('Revoke cancelled while its DELETE is out: a late answer leaves the next confirmation open, and isn’t sent again', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const issueKey = async (name: string) => (await fixture.api<IssuedToken>('POST', '/keys', { user_id: adminId, name, grants: [{ camera_id: A, live: true, playback: false }] })).value.item.id;
    const first = await issueKey('Gate opener');
    const second = await issueKey('Gate camera');
    await page.goto(`${fixture.origin}/settings/people`);
    const rows = settingsPage(page, 'people').locator('[data-settings-group="keys"]');
    await expect(rows.locator(`[data-settings-row="key-${second}"]`)).toBeVisible();
    const held = gate();
    let deletes = 0;
    let answered!: () => void;
    const late = new Promise<void>((done) => { answered = done; });
    await page.route(`**/v0/keys/${first}`, async (route) => {
      if (route.request().method() !== 'DELETE') return route.fallback();
      deletes++;
      await held.opened;
      // The server revokes it; the answer is lost on the way back.
      await route.fetch().catch(() => undefined);
      await route.abort('connectionreset').catch(() => undefined);
      answered();
    });
    await rows.getByRole('button', { name: 'Revoke Gate opener' }).click();
    const confirm = page.locator('[data-settings-dialog="revoke-key"]');
    await confirm.locator('[data-confirm]').click();
    await expect.poll(() => deletes).toBe(1);
    await confirm.getByRole('button', { name: 'Cancel' }).click();
    await expect(confirm).toHaveCount(0);
    await rows.getByRole('button', { name: 'Revoke Gate camera' }).click();
    await expect(confirm).toContainText('Revoke Gate camera?');
    held.release();
    await late;
    await settle(page);
    // Not sent again (its confirmation was cancelled), and the open confirmation is still Gate camera's.
    expect(deletes).toBe(1);
    await expect(confirm).toContainText('Revoke Gate camera?');
    await expect(confirm.locator('[data-confirm]')).toBeEnabled();
    await confirm.locator('[data-confirm]').click();
    await expect(rows.locator(`[data-settings-row="key-${second}"]`)).toHaveCount(0);
    await expect(rows.locator(`[data-settings-row="key-${first}"]`)).toHaveCount(0);
    await page.unroute(`**/v0/keys/${first}`);
  });

  test('For stays with an unresolved pairing: a lost answer, 429 on Check Again, then a For change sends nothing until Make Another is confirmed', async ({ context, page }) => {
    await open(context, page);
    await page.goto(`${fixture.origin}/settings/people`);
    const posts: { key: string; user: string }[] = [];
    await page.route('**/v0/pairings', async (route) => {
      posts.push({ key: route.request().headers()['idempotency-key'] ?? '', user: JSON.parse(route.request().postData() ?? '{}').user_id });
      if (posts.length === 1) {
        expect((await route.fetch()).status()).toBe(201);
        return route.abort('connectionreset');
      }
      if (posts.length <= 3) {
        return route.fulfill({ status: 429, headers: { 'Retry-After': posts.length === 2 ? '1' : '30' }, contentType: 'application/json',
          body: JSON.stringify({ code: 'rate_limited', message: 'Too many requests.' }) });
      }
      return route.fallback();
    });
    await page.locator('[data-people-pair]').click();
    const sheet = page.locator('[data-settings-dialog="pairing"]');
    await expect(sheet.locator('[data-pairing-state="unresolved"]')).toBeVisible();
    const check = sheet.locator('[data-pairing-check]');
    await expect(check).toBeEnabled({ timeout: 3_000 });
    await check.click();
    await expect(check).toHaveText(/Check Again in \d+ s/);
    expect(posts).toHaveLength(3);
    // Changing For while it is unresolved asks first; Cancel leaves the unresolved attempt as it was.
    const choose = sheet.locator('[data-pairing-for]');
    await choose.selectOption(samId);
    const another = page.locator('[data-settings-dialog="pairing-another"]');
    await expect(another).toContainText('Make another code for Sam?');
    await expect(another).toContainText('The earlier code may already exist.');
    await settle(page);
    expect(posts).toHaveLength(3);
    await another.getByRole('button', { name: 'Cancel' }).click();
    await expect(another).toHaveCount(0);
    await expect(choose).toHaveValue(adminId);
    await expect(sheet.locator('[data-pairing-state="unresolved"]')).toBeVisible();
    expect(posts).toHaveLength(3);
    // Confirmed: a new code for Sam, with a new key.
    await choose.selectOption(samId);
    await another.locator('[data-confirm]').click();
    await expect(sheet.locator('[data-pairing-qr]')).toBeVisible();
    expect(posts).toHaveLength(4);
    expect(posts[3].user).toBe(samId);
    expect(posts[3].key).not.toBe(posts[0].key);
    await expect(choose).toHaveValue(samId);
    await sheet.locator('[data-pairing-done]').click();
    await page.unroute('**/v0/pairings');
  });

  test('Retry-After on any answer holds Check Again; past the receipt window the sheets stop checking, and Make Another asks first', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    await page.clock.install();
    await page.goto(`${fixture.origin}/settings/people`);
    const keys: string[] = [];
    await page.route('**/v0/pairings', async (route) => {
      keys.push(route.request().headers()['idempotency-key'] ?? '');
      if (keys.length === 1) {
        expect((await route.fetch()).status()).toBe(201);
        return route.abort('connectionreset');
      }
      if (keys.length <= 3) {
        // A 429, then a 502: both with Retry-After.
        return route.fulfill({ status: keys.length === 2 ? 429 : 502, headers: { 'Retry-After': '20' }, contentType: 'application/json',
          body: JSON.stringify({ code: 'unavailable', message: 'Not now.' }) });
      }
      return route.fallback();
    });
    await page.locator('[data-people-pair]').click();
    const sheet = page.locator('[data-settings-dialog="pairing"]');
    const check = sheet.locator('[data-pairing-check]');
    await expect(check).toHaveText(/Check Again in \d+ s/);
    await page.clock.fastForward(21_000);
    await expect(check).toBeEnabled();
    await check.click();
    // The 502's Retry-After is kept: not sent again by itself, and Check Again waits.
    await expect(check).toHaveText(/Check Again in \d+ s/);
    await settle(page);
    expect(keys).toHaveLength(3);
    // 23 hours after the first send its receipt could be gone: no more checking.
    await page.clock.fastForward('23:00:00');
    await expect(sheet.locator('[data-pairing-state="too-late"]')).toContainText('It can no longer be checked whether the code was made.');
    await expect(check).toHaveCount(0);
    await sheet.locator('[data-pairing-again]').click();
    const another = page.locator('[data-settings-dialog="pairing-another"]');
    await expect(another).toContainText('The earlier code may already exist.');
    expect(keys).toHaveLength(3);
    await another.locator('[data-confirm]').click();
    // A new request with a new key (its code then looks expired here, the page's clock being a day ahead of the server's).
    await expect.poll(() => keys.length).toBe(4);
    expect(keys[3]).not.toBe(keys[0]);
    await expect(sheet.locator('[data-pairing-state="too-late"]')).toHaveCount(0);
    await sheet.locator('[data-pairing-done]').click();
    await page.unroute('**/v0/pairings');

    // New Key: the same window, then it points to Integration keys.
    let posts = 0;
    await page.route('**/v0/keys', async (route) => {
      if (route.request().method() !== 'POST') return route.fallback();
      if (++posts <= 2) return route.abort('connectionreset');
      return route.fallback();
    });
    await page.locator('[data-key-new]').click();
    const keySheet = page.locator('[data-settings-dialog="new-key"]');
    await keySheet.locator('[data-key-name]').fill('Late hub');
    await keySheet.locator(`[data-grant-row="${A}"] [data-grant="live"]`).check();
    await keySheet.locator('[data-key-create]').click();
    await expect(keySheet.locator('[data-key-unresolved]')).toBeVisible();
    expect(posts).toBe(2);
    await page.clock.fastForward('23:00:00');
    await expect(keySheet.locator('[data-key-too-late]')).toContainText('It can no longer be checked whether the key was made. Check Integration keys');
    await expect(keySheet.locator('[data-key-check]')).toHaveCount(0);
    await keySheet.locator('[data-key-again]').click();
    const anotherKey = page.locator('[data-settings-dialog="key-another"]');
    await expect(anotherKey).toContainText('The earlier key may already exist.');
    expect(posts).toBe(2);
    await anotherKey.getByRole('button', { name: 'Cancel' }).click();
    await keySheet.getByRole('button', { name: 'Done' }).click();
    await page.unroute('**/v0/keys');
  });

  test('the grant conflict preview stays true: another admin restores Live before the click, and the preview updates before anything is sent', async ({ context, page }) => {
    await open(context, page);
    const [A] = fixture.cameras.map((camera) => camera.id);
    const name = fixture.cameras[0].name;
    const current = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    await fixture.user(samId, { ...current.value.value, grants: [{ camera_id: A, live: true, playback: true }] }, current.etag);
    await page.goto(`${fixture.origin}/settings/people/${samId}`);
    const box = (which: 'live' | 'playback') => page.locator(`[data-grant-row="${A}"] [data-grant="${which}"]`);
    await expect(box('playback')).toBeChecked();
    let first = true;
    await page.route(`**/v0/users/${samId}`, async (route) => {
      if (route.request().method() !== 'PUT' || !first) return route.fallback();
      first = false;
      const now = await fixture.api<Item_for_User>('GET', '/users/' + samId);
      await fixture.user(samId, { ...now.value.value, grants: [{ camera_id: A, live: false, playback: true }] }, now.etag);
      return route.fallback();
    });
    await box('playback').uncheck();
    const line = page.locator(`[data-grant-line="${A}"]`);
    await expect(line).toContainText(`If you still turn off Recordings, ${name} will have: no access.`);
    const sent = writes(page);
    // Another admin turns Live back on.
    const now = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    await fixture.user(samId, { ...now.value.value, grants: [{ camera_id: A, live: true, playback: true }] }, now.etag);
    await expect(box('live')).toBeChecked();
    await expect(line).toContainText(`If you still turn off Recordings, ${name} will have: live only.`);
    expect(sent).toEqual([]);
    await line.getByRole('button', { name: `Turn off Recordings for ${name}` }).click();
    await expect.poll(async () => (await user(samId)).value.grants.find((grant) => grant.camera_id === A)).toEqual({ camera_id: A, live: true, playback: false });
    // Another admin turns Recordings off itself while the line is open: the line goes, nothing left to do.
    await page.unroute(`**/v0/users/${samId}`);
    const again = await fixture.api<Item_for_User>('GET', '/users/' + samId);
    await fixture.user(samId, { ...again.value.value, grants: [{ camera_id: A, live: true, playback: true }] }, again.etag);
    await expect(box('playback')).toBeChecked();
  });

  test('the no-admin-device warning is worked out again at confirm, against the time then', async ({ context, page }) => {
    await open(context, page);
    const ann = crypto.randomUUID();
    await fixture.user(ann, { name: 'Ann', role: 'admin', grants: [] });
    const before = new Set((await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/devices?limit=200')).value.items.map((item) => item.id));
    await fixture.sessionCookie(ann);
    const annDevice = (await fixture.api<Page_for_Item_for_PrincipalToken>('GET', '/devices?limit=200')).value.items.find((item) => !before.has(item.id))!;
    expect(annDevice.value.expires_us).toBeTruthy();
    await page.clock.install();
    await page.goto(`${fixture.origin}/settings/people/${adminId}`);
    const puts: string[] = [];
    await page.route(`**/v0/users/${adminId}`, async (route) => {
      if (route.request().method() !== 'PUT') return route.fallback();
      puts.push(route.request().postData() ?? '');
      return route.abort('failed');
    });
    await page.locator('[data-role-option="viewer"]').click();
    const sheet = page.locator('[data-settings-dialog="demote-myself"]');
    await expect(sheet).toBeVisible();
    await expect(sheet.locator('[data-no-admin-device]')).toHaveCount(0);
    // Ann's only device expires while this is open.
    await page.clock.setSystemTime(new Date(annDevice.value.expires_us! / 1000 + 60_000));
    await sheet.locator('[data-confirm]').click();
    await expect(sheet.locator('[data-no-admin-device]')).toHaveText(NO_ADMIN_DEVICE);
    await settle(page);
    expect(puts).toEqual([]);
    await sheet.getByRole('button', { name: 'Cancel' }).click();
    await page.unroute(`**/v0/users/${adminId}`);
    await fixture.api('DELETE', '/devices/' + annDevice.id);
    await fixture.api('DELETE', '/users/' + ann, undefined, { 'If-Match': '"1"' });
  });

  test('on a phone, Admin and Viewer, the grant conflict button and a tall grant cell’s box are all at least 44 px to tap', async ({ browser, browserName }) => {
    test.skip(browserName !== 'chromium', 'a coarse pointer needs isMobile, which only Chrome takes');
    const [A] = fixture.cameras.map((camera) => camera.id);
    const name = fixture.cameras[0].name;
    const context = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 } });
    try {
      const page = await context.newPage();
      await open(context, page, { width: 390, height: 844 });
      const current = await fixture.api<Item_for_User>('GET', '/users/' + samId);
      await fixture.user(samId, { ...current.value.value, grants: [{ camera_id: A, live: true, playback: true }] }, current.etag);
      await fixture.rename(0, 'The camera over the back garden gate by the shed');
      await page.goto(`${fixture.origin}/settings/people/${samId}`);
      expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(true);
      for (const role of ['admin', 'viewer']) {
        const box = await page.locator(`[data-role-option="${role}"]`).boundingBox();
        expect(box!.height, role).toBeGreaterThanOrEqual(44);
      }
      const cell = page.locator(`[data-grant-row="${A}"] td.box`).first();
      await expect(page.locator(`[data-grant-row="${A}"]`)).toContainText('by the shed');
      const td = (await cell.boundingBox())!;
      const label = (await cell.locator('label').boundingBox())!;
      expect(td.height).toBeGreaterThan(44);
      expect(label.height).toBeGreaterThanOrEqual(td.height - 2);
      expect(label.width).toBeGreaterThanOrEqual(td.width - 2);
      // The conflict line's button.
      let first = true;
      await page.route(`**/v0/users/${samId}`, async (route) => {
        if (route.request().method() !== 'PUT' || !first) return route.fallback();
        first = false;
        const now = await fixture.api<Item_for_User>('GET', '/users/' + samId);
        await fixture.user(samId, { ...now.value.value, grants: [{ camera_id: A, live: false, playback: true }] }, now.etag);
        return route.fallback();
      });
      await page.locator(`[data-grant-row="${A}"] [data-grant="playback"]`).uncheck();
      const button = page.locator(`[data-grant-line="${A}"] [data-row-line-action]`);
      await expect(button).toBeVisible();
      expect((await button.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    } finally {
      await fixture.rename(0, name);
      await context.close();
    }
  });

  test('saves the owner’s screenshots at 1440×900 and on a phone in portrait, the QR code a fixture invitation’s', async ({ browser, browserName }) => {
    const dir = process.env.SW_PEOPLE_SHOTS;
    test.skip(!dir || browserName !== 'chromium', 'set SW_PEOPLE_SHOTS to a directory to save the screenshots (Chrome only)');
    // No picture can reach a shot (Settings draws none: the count says so), and the QR code holds the API's fixture
    // invitation, not one this server issued.
    const refused: string[] = [];
    async function guard(context: BrowserContext) {
      await context.route('**/*', (route) => {
        const request = route.request();
        const kind = request.resourceType();
        if ((kind === 'image' || kind === 'media') && !new URL(request.url()).pathname.endsWith('.svg')) {
          refused.push(request.url());
          return route.abort();
        }
        if (new URL(request.url()).pathname === '/v0/pairings') {
          // 4:52 left when the shot is taken.
          const body = { ...fixtureInvitation, expires_us: Math.floor(Date.now() * 1000 + 292.6e6) };
          return route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(body) });
        }
        return route.fallback();
      });
    }
    async function shoot(context: BrowserContext, page: Page, name: string, size: { width: number; height: number }) {
      await open(context, page, size);
      await guard(context);
      await page.goto(`${fixture.origin}/settings/people`);
      await expect(page.locator('[data-settings-group="people"]')).toBeVisible();
      await page.screenshot({ path: `${dir}/people-${name}.png` });
      await page.goto(`${fixture.origin}/settings/people/${samId}`);
      await expect(page.locator('[data-grants]')).toBeVisible();
      await page.screenshot({ path: `${dir}/person-${name}.png` });
      await page.goto(`${fixture.origin}/settings/people`);
      await page.locator('[data-people-pair]').click();
      await expect(page.locator('[data-pairing-qr]')).toBeVisible();
      expect(JSON.parse(decodeQr(await qrFrom(page)).text)).toEqual(fixtureInvitation.payload);
      await page.screenshot({ path: `${dir}/sign-in-device-${name}.png` });
    }
    const desk = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1 });
    await shoot(desk, await desk.newPage(), '1440', { width: 1440, height: 900 });
    await desk.close();
    const phone = await browser.newContext({ ignoreHTTPSErrors: true, hasTouch: true, isMobile: true, viewport: { width: 390, height: 844 }, deviceScaleFactor: 3 });
    await shoot(phone, await phone.newPage(), 'phone', { width: 390, height: 844 });
    await phone.close();
    expect(refused).toEqual([]);
  });
});
