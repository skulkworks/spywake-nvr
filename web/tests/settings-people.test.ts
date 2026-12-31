// Settings → People: a person's grants saved one camera at a
// time through the save engine and read back; the last admin refusal; a lost pairing answer offering Make Another;
// and the words the People page shows. Against the API's fixtures and a fake `/users` server.
import { describe, expect, it } from 'vitest';
import invitation from '../../crates/sw-api/fixtures/invitation.json';
import keyFixture from '../../crates/sw-api/fixtures/key.json';
import userItem from '../../crates/sw-api/fixtures/user.json';
import type { ApiError, Invitation, PrincipalToken, User } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import type { Held } from '../src/ui/accounts';
import type { CatalogCamera } from '../src/ui/cameras';
import { issue, ItemWriter, type EngineContext, type Item } from '../src/ui/settings/engine';
import { outcomeLine } from '../src/ui/settings/lines';
import {
  bareConflict, cameraList, deviceHelp, figuresOf, grantConflictLine, KEY_ANOTHER, keyCandidates, keyExpiresUs, keyHelp, keyScope, nameChange, NO_ADMIN_DEVICE,
  otherAdminSignedIn, PAIRING_ANOTHER, PAIRING_LOST, pairingView, personSummary, putUserBody, removeWords, rightChange, rightsOf,
  rightsWords, roleChange, sameFigures, setRight, shortDate, sortDevices, sortPeople, switchModeChange, userFields, type KeyAttempt, type People,
} from '../src/ui/settings/people';

const ok = <T>(value: T, status = 200): Result<T> => ({ ok: true, value, headers: new Headers(), status });
const fail = <T>(status: number, error: ApiError): Result<T> => ({ ok: false, kind: 'api', code: error.code as never, error, status });
const dropped = <T>(): Result<T> => ({ ok: false, kind: 'network', message: 'The server could not be reached.' });
const clone = <T>(value: T): T => structuredClone(value);

const A = '00000000-0000-4000-8000-000000000002';
const B = '00000000-0000-4000-8000-000000000003';
const C = '00000000-0000-4000-8000-000000000004';
const camera = (id: string, name: string): CatalogCamera => ({ id, name, enabled: true, state: 'active' });
const CATALOG = [camera(A, 'Front porch'), camera(B, 'Carport'), camera(C, 'Barn')];

/** People with these users, devices (with an expiry when given) and keys. */
function peopleWith(users: [string, 'admin' | 'viewer'][], devices: [string, string, number?][], keys: [string, string][]): People {
  const token = (user: string, expires?: number): PrincipalToken => ({ user_id: user, name: 'token', created_us: 1, expires_us: expires ?? null });
  return {
    users: new Map(users.map(([id, role]) => [id, { id, version: 1, value: { name: id, role, grants: [] } }])),
    devices: new Map(devices.map(([id, user, expires]) => [id, { id, version: 1, value: token(user, expires) }])),
    keys: new Map(keys.map(([id, user]) => [id, { id, version: 1, value: token(user) }])),
  };
}

/** One person on a fake server, as `/users/{id}` answers: PUT with If-Match, the last admin rule, GET. */
class Users {
  item: Item<User> = { version: userItem.version, value: clone(userItem.value) as User };
  /** Other admins on the server: with none, this person can't stop being an admin. */
  otherAdmins = 0;
  readonly puts: { version: number; body: unknown }[] = [];

  elsewhere(apply: (user: User) => User) {
    this.item = { version: this.item.version + 1, value: apply(clone(this.item.value)) };
  }

  read = async (): Promise<Result<Item<User>>> => ok(clone(this.item));

  write = async (value: User, version: number): Promise<Result<Item<User>>> => {
    const body = putUserBody(value);
    this.puts.push({ version, body: clone(body) });
    if (version !== this.item.version) return fail(412, { code: 'stale_version', message: 'Stale.', current_version: this.item.version });
    if (this.item.value.role === 'admin' && body.role !== 'admin' && this.otherAdmins === 0) {
      return fail(409, { code: 'last_admin', message: 'The last admin cannot be removed.' });
    }
    this.item = { version: this.item.version + 1, value: clone(body) as User };
    return ok(clone(this.item));
  };
}

const context: EngineContext = { connected: () => true };
const writerFor = (server: Users) => new ItemWriter<User>({
  read: () => server.read(),
  write: (value, version) => server.write(value, version),
  fields: userFields,
}, context, clone(server.item));

describe('a person’s grants', () => {
  it('round trip: ticking a box sends that camera’s grant, keeps the others, and the server’s answer is what shows', async () => {
    const server = new Users();
    const writer = writerFor(server);
    // The fixture viewer has live and recordings on A; tick Carport's live, then untick A's recordings.
    const first = await writer.save(writer.begin(), rightChange(B, 'live', true));
    expect(first.kind).toBe('saved');
    expect(server.puts[0]).toEqual({ version: 1, body: { name: 'Viewer', role: 'viewer', grants: [
      { camera_id: A, live: true, playback: true }, { camera_id: B, live: true, playback: false },
    ] } });
    const second = await writer.save(writer.begin(), rightChange(A, 'playback', false));
    expect(second.kind).toBe('saved');
    expect(server.item.version).toBe(3);
    expect(rightsOf(writer.shown?.value.grants, A)).toMatchObject({ live: true, playback: false });
    expect(rightsOf(writer.shown?.value.grants, B)).toMatchObject({ live: true, playback: false });
    // Unticking the last right of a camera takes its grant out of the list.
    await writer.save(writer.begin(), rightChange(B, 'live', false));
    expect(server.item.value.grants).toEqual([{ camera_id: A, live: true, playback: false }]);
  });

  it('another camera’s grant changed on another device: sent again once, both kept', async () => {
    const server = new Users();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere((user) => setRight(user, C, 'playback', true));
    const outcome = await writer.save(baseline, rightChange(B, 'live', true));
    expect(outcome.kind).toBe('saved');
    expect(server.puts.map((put) => put.version)).toEqual([1, 2]);
    expect(rightsOf(server.item.value.grants, C)).toMatchObject({ live: false, playback: true });
    expect(rightsOf(server.item.value.grants, B)).toMatchObject({ live: true, playback: false });
  });

  it('the same camera’s grant changed on another device: not made, and the line’s button names the exact change and what it leaves', async () => {
    // The fixture viewer has live and recordings on Front porch. Another admin clears Live while this page clears Recordings.
    const server = new Users();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere((user) => setRight(user, A, 'live', false));
    const outcome = await writer.save(baseline, rightChange(A, 'playback', false));
    expect(outcome.kind).toBe('conflict');
    expect(server.item.value.grants).toEqual([{ camera_id: A, live: false, playback: true }]);
    const line = grantConflictLine(outcome, { cameraId: A, camera: 'Front porch', which: 'playback', on: false });
    expect(line).toEqual({
      tone: 'slow',
      text: 'Changed on another device a moment ago, to recordings only, so your change wasn’t made. If you still turn off Recordings, Front porch will have: no access.',
      action: { label: 'Turn off Recordings for Front porch', kind: 'change-to' },
    });
    // The button resubmits that one change on the current version: what it said is what the server has.
    expect((await writer.save(writer.begin(), rightChange(A, 'playback', false))).kind).toBe('saved');
    expect(rightsWords(rightsOf(server.item.value.grants, A))).toBe('no access');
    // A change elsewhere that already made it: said, with nothing to press.
    const again = writerFor(server);
    const before = again.begin();
    server.elsewhere((user) => setRight(user, B, 'live', true));
    const made = await again.save(before, rightChange(B, 'live', true));
    expect(grantConflictLine(made, { cameraId: B, camera: 'Carport', which: 'live', on: true }))
      .toEqual({ tone: 'slow', text: 'Changed on another device a moment ago, to live only, as you wanted.' });
  });

  it('a grant with neither right reads the same as no grant', () => {
    const user: User = { name: 'S', role: 'viewer', grants: [{ camera_id: A, live: false, playback: false }] };
    expect(userFields(user, `grants.${A}`)).toEqual(userFields({ ...user, grants: [] }, `grants.${A}`));
    expect(setRight(user, B, 'playback', true).grants).toEqual([...user.grants, { camera_id: B, live: false, playback: true }]);
  });
});

describe('the last admin', () => {
  it('can’t be made a viewer: the server refuses with last_admin and the row says why', async () => {
    const server = new Users();
    server.item = { version: 4, value: { name: 'Alex', role: 'admin', grants: [] } };
    const writer = writerFor(server);
    const outcome = await writer.save(writer.begin(), roleChange('viewer'));
    expect(outcome).toMatchObject({ kind: 'refused', status: 409, code: 'last_admin' });
    expect(server.item.value.role).toBe('admin');
    expect(writer.shown?.value.role).toBe('admin');
    expect(outcomeLine(outcome, { say: (user) => user.role, shown: writer.shown!.value }))
      .toEqual({ tone: 'bad', text: 'Someone has to stay an admin of this server.' });
    // With another admin, the same change is made.
    server.otherAdmins = 1;
    expect((await writer.save(writer.begin(), roleChange('viewer'))).kind).toBe('saved');
  });

  it('a rename sends the whole person with only the name changed', async () => {
    const server = new Users();
    const writer = writerFor(server);
    await writer.save(writer.begin(), nameChange('Sam'));
    expect(server.puts[0].body).toEqual({ ...userItem.value, name: 'Sam' });
  });
});

describe('signing in a new device', () => {
  const asked = (answers: (() => Result<Invitation>)[]) => {
    const keys: string[] = [];
    const run = async (key: string) => {
      keys.push(key);
      return (answers.shift() ?? (() => fail<Invitation>(500, { code: 'unavailable', message: 'No.' })))();
    };
    return { keys, run };
  };

  it('shows the invitation the server made', async () => {
    const { run } = asked([() => ok(invitation as Invitation, 201)]);
    expect(pairingView(await issue(context, run))).toEqual({ kind: 'shown', invitation });
  });

  it('a lost answer, then already_issued on the same key: the code can’t be shown, so Make Another', async () => {
    const { keys, run } = asked([dropped, () => fail(409, { code: 'already_issued', message: 'Issued already.' })]);
    const view = pairingView(await issue(context, run));
    expect(view).toEqual({ kind: 'lost' });
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
    expect(PAIRING_LOST).toMatch(/can’t be shown/);
    // Make Another is a new action with a new key.
    const again = asked([() => ok(invitation as Invitation, 201)]);
    expect(pairingView(await issue(context, again.run)).kind).toBe('shown');
    expect(again.keys[0]).not.toBe(keys[0]);
  });

  it('no answer at all, even on the repeat: unresolved, and Check Again asks with the same key', async () => {
    const { keys, run } = asked([dropped, dropped, () => fail(409, { code: 'already_issued', message: 'Issued already.' })]);
    const view = pairingView(await issue(context, run));
    expect(view).toMatchObject({ kind: 'unresolved', retryAfterMs: null });
    expect(keys).toHaveLength(2);
    if (view.kind !== 'unresolved') throw new Error('unresolved expected');
    expect(pairingView(await issue(context, run, { resume: view.invocation, unresolved: bareConflict }))).toEqual({ kind: 'lost' });
    expect(new Set(keys).size).toBe(1);
  });

  it('a lost answer, then 429 on the same key: still unresolved with that key, after the Retry-After', async () => {
    const limited = (): Result<Invitation> => ({ ok: false, kind: 'api', code: 'rate_limited', status: 429, retryAfter: 3,
      error: { code: 'rate_limited', message: 'The server limited the request rate.' } });
    const { keys, run } = asked([dropped, limited, () => ok(invitation as Invitation, 201)]);
    const view = pairingView(await issue(context, run, { unresolved: bareConflict }));
    expect(view).toMatchObject({ kind: 'unresolved', retryAfterMs: 3000 });
    if (view.kind !== 'unresolved') throw new Error('unresolved expected');
    // Check Again: the same key again, never a fresh one.
    expect(pairingView(await issue(context, run, { resume: view.invocation, unresolved: bareConflict })).kind).toBe('shown');
    expect(keys).toEqual([keys[0], keys[0], keys[0]]);
    // A 429 on a first send means nothing was made: that one is a refusal, and Try Again may use a new key.
    const first = asked([limited]);
    expect(pairingView(await issue(context, first.run, { unresolved: bareConflict })).kind).toBe('failed');
    expect(PAIRING_ANOTHER).toMatch(/may already exist/);
    expect(KEY_ANOTHER).toMatch(/may already exist; check Integration keys and revoke it if you don’t need it/);
  });

  it('nothing is sent while the server isn’t answering', async () => {
    const { keys, run } = asked([]);
    const view = pairingView(await issue({ connected: () => false }, run));
    expect(view.kind).toBe('failed');
    expect(keys).toEqual([]);
  });
});

describe('what the People page says', () => {
  const sam: User = { name: 'Sam', role: 'viewer', grants: [{ camera_id: A, live: true, playback: true }, { camera_id: B, live: true, playback: false }] };

  it('each person: an admin sees everything; a viewer’s live and recordings counted over the cameras still here', () => {
    expect(personSummary({ name: 'Alex', role: 'admin', grants: [] }, CATALOG, 3)).toBe('Every camera, live and recordings, and all settings · 3 devices');
    expect(personSummary(sam, CATALOG, 1)).toBe('Live: 2 cameras · Recordings: Front porch · 1 device');
    expect(personSummary({ ...sam, grants: [{ camera_id: A, live: true, playback: false }] }, CATALOG, 1)).toBe('Live: Front porch · no recordings · 1 device');
    // A grant for a removed camera grants nothing.
    expect(personSummary({ ...sam, grants: [{ camera_id: 'gone', live: true, playback: true }] }, CATALOG, 0)).toBe('No cameras yet · no devices');
  });

  it('a key: its cameras, person, when made and when it expires, in the server’s time zone', () => {
    const now = Date.UTC(2026, 11, 16, 12) * 1000;
    const key: PrincipalToken = {
      user_id: keyFixture.user_id, name: keyFixture.name, created_us: Date.UTC(2026, 11, 12, 9) * 1000,
      expires_us: Date.UTC(2027, 5, 12, 9) * 1000, grants: [{ camera_id: A, live: true, playback: false }, { camera_id: B, live: true, playback: true }],
    };
    expect(keyScope(key.grants, CATALOG)).toBe('Front porch and Carport: live; Carport: recordings');
    expect(keyHelp(key, 'Alex', CATALOG, now, 'Europe/London')).toBe('Alex · Front porch and Carport: live; Carport: recordings · made 12 Dec · expires 12 Jun 2027');
    expect(keyScope(keyFixture.grants, CATALOG)).toBe('Front porch: recordings');
    expect(keyScope([], CATALOG)).toBe('No cameras');
    expect(cameraList(['a', 'b', 'c'])).toBe('a, b and c');
    expect(cameraList(['a', 'b', 'c', 'd'])).toBe('4 cameras');
  });

  it('a device: person, when added and when it signs out; dates are the server zone’s', () => {
    const now = Date.UTC(2026, 11, 16, 12) * 1000;
    const device: PrincipalToken = { user_id: 'u', name: 'Kitchen iPad', created_us: Date.UTC(2026, 11, 9, 23, 30) * 1000, expires_us: Date.UTC(2027, 0, 8, 12) * 1000 };
    expect(deviceHelp(device, 'Sam', now, 'Europe/London')).toBe('Sam · added 9 Dec · signs out 8 Jan 2027');
    // 23:30 UTC is already the 10th in Tokyo.
    expect(deviceHelp({ ...device, expires_us: null }, null, now, 'Asia/Tokyo')).toBe('added 10 Dec');
    expect(deviceHelp({ ...device, expires_us: now - 1 }, null, now, 'Europe/London')).toBe('added 9 Dec · signed out 16 Dec');
    expect(deviceHelp({ ...device, parent_id: 'phone' }, 'Sam', now, 'Europe/London', 'Sam’s iPhone'))
      .toBe('Sam · Opened from Sam’s iPhone · added 9 Dec · signs out 8 Jan 2027');
    expect(shortDate(now, now, 'Not/A_Zone')).toBe('16 Dec');
  });

  it('orders: admins first then by name; this device first, then by person, newest first', () => {
    const held = <T>(id: string, value: T, version = 1): Held<T> => ({ id, version, value });
    const people = sortPeople([held('3', sam), held('1', { name: 'Zed', role: 'admin', grants: [] } as User), held('2', { name: 'Hall tablet', role: 'viewer', grants: [] } as User)]);
    expect(people.map((person) => person.value.name)).toEqual(['Zed', 'Hall tablet', 'Sam']);
    const users = new Map(people.map((person) => [person.id, person]));
    const token = (user: string, created: number): PrincipalToken => ({ user_id: user, name: 'd', created_us: created });
    const devices = sortDevices([held('a', token('3', 1)), held('b', token('2', 5)), held('c', token('3', 9)), held('me', token('1', 0))], users, 'me');
    expect(devices.map((device) => device.id)).toEqual(['me', 'b', 'c', 'a']);
  });

  it('Remove Person… says what goes with them', () => {
    expect(removeWords('Sam', 0, 0)).toBe('Sam can’t use this server any more.');
    expect(removeWords('Sam', 1, 0)).toBe('Sam can’t use this server any more. Their device is signed out at once.');
    expect(removeWords('Sam', 2, 3)).toBe('Sam can’t use this server any more. Their 2 devices are signed out and their 3 keys are revoked at once.');
    expect(removeWords('Sam', 0, 1)).toBe('Sam can’t use this server any more. Their key is revoked at once.');
  });

  it('a lost key answer: only a key new since the attempt, matching its name, person, expiry and cameras, inside its window', () => {
    const since = 1_800_000_000_000_000;
    const grants = [{ camera_id: A, live: true, playback: false }];
    const token = (name: string, user: string, created: number, expires: number | null = null, scope = grants): PrincipalToken =>
      ({ user_id: user, name, created_us: created, expires_us: expires, grants: scope });
    const held = (id: string, value: PrincipalToken) => ({ id, version: 1, value });
    // The same name for the same person a minute earlier, listed before the attempt.
    const earlier = held('k0', token('Home Assistant', 'u', since - 60e6));
    const attempt: KeyAttempt = { userId: 'u', name: ' Home Assistant ', expiresUs: null, grants, before: new Set(['k0']), sinceUs: since, untilUs: since + 12e6 };
    expect(keyCandidates([earlier], attempt)).toEqual({ kind: 'none' });
    // Even inside the window, a key that was there before is never a candidate.
    expect(keyCandidates([held('k0', token('Home Assistant', 'u', since + 1e6))], attempt)).toEqual({ kind: 'none' });
    const made = held('k1', token('Home Assistant', 'u', since + 2e6));
    expect(keyCandidates([earlier, made], attempt)).toEqual({ kind: 'one', key: made });
    // Another person, expiry, cameras, or a time outside the window: not this attempt's.
    for (const other of [token('Home Assistant', 'v', since + 2e6), token('Home Assistant', 'u', since + 2e6, since + 30 * 86_400e6),
      token('Home Assistant', 'u', since + 2e6, null, [{ camera_id: A, live: true, playback: true }]), token('Home Assistant', 'u', since + 600e6),
      token('Other', 'u', since + 2e6)]) {
      expect(keyCandidates([earlier, held('k2', other)], attempt)).toEqual({ kind: 'none' });
    }
    // Two new keys that can't be told apart: said, and neither is offered for revoking.
    const twin = held('k3', token('Home Assistant', 'u', since + 3e6));
    expect(keyCandidates([made, twin], attempt)).toEqual({ kind: 'alike', keys: [made, twin] });
    expect(keyExpiresUs('never', since)).toBeNull();
    expect(keyExpiresUs('30', since)).toBe(since + 30 * 86_400e6);
  });

  it('Remove Person…’s figures: the person’s devices and keys by ID, compared as sets', () => {
    const people = peopleWith([['me', 'admin'], ['sam', 'viewer']], [['d1', 'sam'], ['d2', 'sam'], ['d3', 'me']], [['k1', 'sam']]);
    const shown = figuresOf(people, 'sam');
    expect(shown).toEqual({ devices: ['d1', 'd2'], keys: ['k1'] });
    expect(sameFigures(shown, figuresOf(peopleWith([['sam', 'viewer']], [['d2', 'sam'], ['d1', 'sam']], [['k1', 'sam']]), 'sam'))).toBe(true);
    expect(sameFigures(shown, figuresOf(peopleWith([['sam', 'viewer']], [['d1', 'sam'], ['d2', 'sam']], [['k1', 'sam'], ['k2', 'sam']]), 'sam'))).toBe(false);
  });

  it('no admin left with a device: warned when the last admin with one is demoted or removed', () => {
    const now = 1_800_000_000_000_000;
    const people = peopleWith([['me', 'admin'], ['ann', 'admin'], ['sam', 'viewer']], [['d1', 'me'], ['d2', 'sam']], []);
    // Ann has no device: demoting myself leaves nobody to change settings from a browser.
    expect(otherAdminSignedIn(people, 'me', now)).toBe(false);
    // Removing Ann leaves me, with this device.
    expect(otherAdminSignedIn(people, 'ann', now)).toBe(true);
    // A device that has signed out doesn't count; one that hasn't yet does.
    expect(otherAdminSignedIn(peopleWith([['me', 'admin'], ['ann', 'admin']], [['d1', 'ann', now - 1]], []), 'me', now)).toBe(false);
    expect(otherAdminSignedIn(peopleWith([['me', 'admin'], ['ann', 'admin']], [['d1', 'ann', now + 1]], []), 'me', now)).toBe(true);
    expect(NO_ADMIN_DEVICE).toBe('No other admin has a signed-in device. Until one signs in, nobody can change this server’s settings from a browser; the server’s computer can still sign one in.');
  });
});

it('who can switch: an earlier answer never undoes a later press', async () => {
  const server = new Users();
  const write = server.write;
  let answer = () => {};
  server.write = async (value, version) => {
    if (server.puts.length === 1) await new Promise<void>((done) => { answer = done; });
    return write(value, version);
  };
  const writer = writerFor(server);
  const on = writer.save(writer.begin(), switchModeChange(true));
  const off = writer.save(writer.begin(), switchModeChange(false));
  expect(Boolean(writer.shown?.value.can_switch_mode)).toBe(false);
  await on;
  expect(server.item.value.can_switch_mode).toBe(true);
  expect(Boolean(writer.shown?.value.can_switch_mode)).toBe(false);
  answer();
  await off;
  expect([server.item.value.can_switch_mode, Boolean(writer.shown?.value.can_switch_mode)]).toEqual([false, false]);
});
