import { writable, get } from 'svelte/store';
import { settingsWrites, WriteSession } from '../src/ui/settings/write-session';
import type { SessionStore } from '../src/ui/session';
// The Settings save engine against the API's fixtures: a fake server that keeps one
// item with a version and answers PUT, DELETE and GET as the API does, including 412 with the fixture's body.
import { afterEach, describe, expect, it, vi } from 'vitest';
import cameraPut from '../../crates/sw-api/fixtures/camera-put.json';
import conflictBody from '../../crates/sw-api/fixtures/conflict.json';
import userItem from '../../crates/sw-api/fixtures/user.json';
import type { ApiError, PutCamera, User } from '../src/lib/sw/api';
import type { Result } from '../src/lib/sw/control';
import {
  action, answered, create, FormDraft, Invocation, issue, ItemWriter, Lifetime, revoke, sameValue, SLOW_MS, UNCLEAR_MS, type Change, type EngineContext, type Item,
  type Outcome, type Progress,
} from '../src/ui/settings/engine';
import { grantKey, leafKey, pathField, settingsFields } from '../src/ui/settings/fields';
import { actionLine, outcomeLine, titleCase } from '../src/ui/settings/lines';
import { nameChange as personNameChange, rightChange, userFields } from '../src/ui/settings/people';

type Camera = PutCamera;
const ok = <T>(value: T, status = 200): Result<T> => ({ ok: true, value, headers: new Headers(), status });
const fail = <T>(status: number, error: ApiError): Result<T> =>
  ({ ok: false, kind: 'api', code: error.code as never, error, status });
const dropped = <T>(): Result<T> => ({ ok: false, kind: 'network', message: 'The server could not be reached.' });

const clone = <T>(value: T): T => structuredClone(value);
const DAY_US = 86_400_000_000;
const keep = (value: Camera) => value.settings?.main?.find((leaf) => leaf.key === 'max_age_us')?.value as number | undefined;
const withKeep = (days: number) => (value: Camera): Camera => ({
  ...value,
  settings: { main: [...(value.settings?.main ?? []).filter((leaf) => leaf.key !== 'max_age_us'), { key: 'max_age_us', value: days * DAY_US }], sub: value.settings?.sub ?? [] },
});
const keepChange = (days: number): Change<Camera> => ({ fields: [leafKey('main', 'max_age_us')], apply: withKeep(days) });
const nameChange = (name: string): Change<Camera> => ({ fields: ['name'], apply: (value) => ({ ...value, name }) });
const daysOf = (value: Camera) => `${Math.round((keep(value) ?? 0) / DAY_US)} days`;

/** One camera on a fake server: PUT with If-Match, GET, DELETE, with the API's 412 (fixture `conflict.json`). */
class FakeServer {
  item: Item<Camera> = { version: 3, value: clone(cameraPut) as Camera };
  removed = false;
  readonly puts: { version: number; value: Camera }[] = [];
  /** What the next PUT answers instead of applying, when set: a dropped connection, a 5xx, a refusal. */
  next: (() => Result<Item<Camera>>) | null = null;
  /** Holds the next PUT's answer until released (a slow server). */
  hold: Promise<void> | null = null;

  /** Another device's change: a new version. */
  elsewhere(apply: (value: Camera) => Camera) {
    this.item = { version: this.item.version + 1, value: apply(clone(this.item.value)) };
  }

  read = async (): Promise<Result<Item<Camera>>> => {
    if (this.removed) return fail(404, { code: 'not_found', message: 'No such camera.' });
    return ok(clone(this.item));
  };

  write = async (value: Camera, version: number): Promise<Result<Item<Camera>>> => {
    this.puts.push({ version, value: clone(value) });
    if (this.hold) await this.hold;
    const next = this.next;
    this.next = null;
    if (next) return next();
    if (this.removed) return fail(404, { code: 'not_found', message: 'No such camera.' });
    if (version !== this.item.version) return fail(412, { ...conflictBody, current_version: this.item.version });
    // The server returns the item it keeps: the name trimmed, as the design says it may differ from what was sent.
    this.item = { version: this.item.version + 1, value: { ...clone(value), name: value.name.trim() } };
    return ok(clone(this.item));
  };

  remove = async (version: number): Promise<Result<unknown>> => {
    if (this.removed) return fail(412, { code: 'stale_version', message: 'Gone.', current_version: null });
    if (version !== this.item.version) return fail(412, { ...conflictBody, current_version: this.item.version });
    this.removed = true;
    return ok({ id: 'cam', version });
  };
}

function writerFor(server: FakeServer, options: Partial<EngineContext> & {
  target?: { key: string; href: string; setting: string; name?: string };
  onSignal?: (signal: AbortSignal) => void;
  mirrored?: () => Item<Camera> | null; deps?: () => Readonly<Record<string, number>>;
} = {}) {
  return new ItemWriter<Camera>({
    target: options.target,
    read: () => server.read(),
    write: (value, version, signal) => {
      options.onSignal?.(signal);
      return server.write(value, version);
    },
    remove: (version) => server.remove(version),
    fields: settingsFields as (value: Camera, key: string) => unknown,
    mirrored: options.mirrored,
    deps: options.deps,
  }, { ...options, connected: options.connected ?? (() => true) }, clone(server.item));
}
const enabledChange = (enabled: boolean): Change<Camera> => ({ fields: ['enabled'], apply: (value) => ({ ...value, enabled }) });
/** Waits until the server has had `n` PUTs. */
const sent = (server: FakeServer, n: number) => vi.waitFor(() => expect(server.puts).toHaveLength(n));
/** A PUT whose answer waits for `release`, the server having applied it already (the answer is what is held). */
function holdAnswer(server: FakeServer) {
  let release!: () => void;
  const gate = new Promise<void>((done) => { release = done; });
  const write = server.write;
  let first = true;
  server.write = async (value, version) => {
    if (!first) return write(value, version);
    first = false;
    const answer = await write(value, version);
    await gate;
    return answer;
  };
  return () => release();
}

afterEach(() => {
  vi.useRealTimers();
});

describe('writes across Settings pages', () => {
  const target = { key: 'camera/driveway', href: '/settings/cameras/driveway', setting: 'Before an event', name: 'Driveway' };
  const refused = () => fail<Item<Camera>>(422, { code: 'invalid', message: 'Refused.' });

  function setup() {
    const server = new FakeServer();
    const page = new Lifetime();
    const notices = vi.fn();
    const session = new WriteSession(notices);
    const signals: AbortSignal[] = [];
    const writer = writerFor(server, { lifetime: () => page, writeSession: () => session, target, onSignal: (signal) => signals.push(signal) });
    const release = holdAnswer(server);
    return { server, page, session, writer, release, notices, signals };
  }

  it('reports a grant queued behind a name save when access is checking at send time', async () => {
    const phase = writable({ phase: 'signed-in' });
    const access = writable('current');
    const recorder = writable({ session: { role: 'admin' } });
    const state = settingsWrites({
      subscribe: phase.subscribe, access, recorder, signInGeneration: () => 1, onSignedOut: () => () => {},
    } as unknown as SessionStore);
    const page = new Lifetime();
    const person = { key: `user/${userItem.id}`, href: `/settings/people/${userItem.id}`, setting: 'Account settings' };
    let release!: () => void;
    const held = new Promise<void>((done) => { release = done; });
    let item: Item<User> = { version: userItem.version, value: { ...userItem.value, role: 'viewer' } };
    const write = vi.fn(async (value: User, version: number) => {
      await held;
      item = { value, version: version + 1 };
      return ok(item);
    });
    const writer = new ItemWriter({ target: person, read: async () => ok(item), write, fields: userFields },
      { lifetime: () => page, writeSession: state.current, connected: () => true }, item);
    const first = writer.save(writer.begin(), personNameChange('Sam'));
    expect(write).toHaveBeenCalledTimes(1);
    const cameraId = item.value.grants[0].camera_id;
    const second = writer.save(writer.begin(), rightChange(cameraId, 'live', false), undefined, 'Live access');
    page.end();
    access.set('checking');
    release();
    await expect(Promise.race([
      Promise.all([first, second]).then(() => 'settled'),
      new Promise((done) => setTimeout(() => done('waiting'), 100)),
    ])).resolves.toBe('settled');
    expect(write).toHaveBeenCalledTimes(1);
    expect(item.value).toMatchObject({ name: 'Sam', grants: userItem.value.grants });
    expect(get(state.notices)).toEqual([{ ...person, name: userItem.value.name, setting: 'Live access' }]);
    access.set('current');
  });

  it.each([false, true])('sends a queued save after its page closes (refused: %s)', async (fails) => {
    const { server, page, writer, release, notices } = setup();
    const first = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    const change = keepChange(20);
    const second = writer.save(writer.begin(), change);
    page.end();
    if (fails) server.next = refused;
    release();
    await Promise.all([first, second]);
    expect(server.puts.map(({ version }) => version)).toEqual([3, 4]);
    expect(keep(server.item.value)).toBe((fails ? 14 : 20) * DAY_US);
    expect(notices).toHaveBeenCalledTimes(fails ? 1 : 0);
  });

  it.each([false, true])('checks the inherited values of a queued field after leaving (defaults moved: %s)', async (moved) => {
    const { server, page, session, release, notices } = setup();
    let version = 1;
    const writer = writerFor(server, { lifetime: () => page, writeSession: () => session, target, deps: () => ({ defaults: version }) });
    const check = vi.fn(async () => ok(0));
    const first = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    const second = writer.save(writer.begin({ defaults: 1 }), { ...keepChange(20), confirmed: { impact: 0, check } });
    if (moved) version++;
    page.end();
    release();
    await Promise.all([first, second]);
    expect(check).not.toHaveBeenCalled();
    expect(server.puts.map(({ version }) => version)).toEqual(moved ? [3] : [3, 4]);
    expect(notices).toHaveBeenCalledTimes(moved ? 1 : 0);
  });

  it('deletes on the version of this writer’s preceding save even if the delete page closes', async () => {
    const { server, page, writer, release, notices } = setup();
    const remove = server.remove;
    let deleted!: () => void;
    const sentDelete = new Promise<void>((done) => { deleted = done; });
    server.remove = async (version) => { const result = await remove(version); deleted(); return result; };
    const save = writer.save(writer.begin(), keepChange(14));
    const deleting = writer.remove(writer.begin());
    await sent(server, 1);
    release();
    await sentDelete;
    page.end();
    await Promise.all([save, deleting]);
    expect(server.removed).toBe(true);
    expect(notices).not.toHaveBeenCalled();
  });

  it('reports the first 412 when leaving cancels a retry’s dependency check', async () => {
    const { server, page, session, notices, release: releaseFirst } = setup();
    let defaults = 1;
    const writer = writerFor(server, { lifetime: () => page, writeSession: () => session, target, deps: () => ({ defaults }) });
    server.next = () => {
      server.elsewhere((value) => ({ ...value, name: 'Another name' }));
      defaults++;
      return fail(412, { ...conflictBody, current_version: server.item.version });
    };
    const check = vi.fn((_signal: AbortSignal) => new Promise<Result<unknown>>(() => {}));
    const saving = writer.save(writer.begin({ defaults }), { ...keepChange(14), confirmed: { impact: 0, check } });
    // This test holds the retry’s read, not the first PUT.
    await sent(server, 1);
    releaseFirst();
    await vi.waitFor(() => expect(check).toHaveBeenCalledTimes(1));
    page.end();
    await saving;
    expect(check.mock.calls[0][0].aborted).toBe(true);
    expect(server.puts).toHaveLength(1);
    expect(notices).toHaveBeenCalledExactlyOnceWith(target);
  });

  it('waits for a deletion confirmed by a GET after the DELETE answer is lost', async () => {
    const server = new FakeServer();
    const visible = writable(true);
    const session = new WriteSession(vi.fn(), () => true, {
      caughtUp: (_, version) => version === 'deleted' && !get(visible),
      subscribe: (check) => visible.subscribe(check),
    });
    const remove = server.remove;
    server.remove = async (version) => {
      await remove(version);
      return dropped();
    };
    const writer = writerFor(server, { target, writeSession: () => session });
    expect(await writer.remove(writer.begin())).toEqual({ kind: 'unclear', observed: 'gone' });
    const wait = session.pendingAt(target.href);
    expect(wait).not.toBeNull();
    visible.set(false);
    await wait;
    expect(session.pendingAt(target.href)).toBeNull();
  });

  it('waits only once for an idle write whose version the mirror never shows', async () => {
    const server = new FakeServer();
    const session = new WriteSession(vi.fn(), () => true, {
      caughtUp: () => false, subscribe: () => () => {},
    });
    const writer = writerFor(server, { target, writeSession: () => session });
    await writer.save(writer.begin(), keepChange(14));
    vi.useFakeTimers();
    const wait = session.pendingAt(target.href);
    expect(wait).not.toBeNull();
    await vi.advanceTimersByTimeAsync(5_000);
    await wait;
    expect(session.pendingAt(target.href)).toBeNull();
    session.life.end();
  });

  it('leaves an unsent save’s offline line to the page while it is open', async () => {
    const { server, page, session, notices, release } = setup();
    let connected = true;
    const writer = writerFor(server, { connected: () => connected, lifetime: () => page, writeSession: () => session, target });
    const first = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    const second = writer.save(writer.begin(), keepChange(20));
    connected = false;
    release();
    await first;
    expect(await second).toEqual({ kind: 'offline' });
    expect(server.puts).toHaveLength(1);
    expect(notices).not.toHaveBeenCalled();
  });

  it('does not notice an off-page form whose read confirms its only field', async () => {
    const { server, page, writer, release, notices } = setup();
    server.next = () => {
      server.elsewhere((value) => ({ ...value, name: 'Gate' }));
      return dropped();
    };
    const save = writer.save(writer.begin(), { ...nameChange('Gate'), review: true });
    await sent(server, 1);
    page.end();
    release();
    await save;
    expect(notices).not.toHaveBeenCalled();
  });

  it('notices an off-page creation when its read finds different values', async () => {
    const { page, session, notices } = setup();
    const adapter = {
      target, put: async () => { page.end(); return dropped<Item<{ name: string }>>(); },
      read: async () => ok({ version: 1, value: { name: 'Other' } }),
      confirms: (value: { name: string }) => value.name === 'Wanted',
    };
    await create({ connected: () => true, lifetime: () => page, writeSession: () => session }, adapter);
    expect(notices).toHaveBeenCalledTimes(1);
    expect(notices.mock.calls[0][0].unclear).toBe(true);
  });

  it('matches the pages using an item independently of the notice link', async () => {
    const { server, session, release, page } = setup();
    const order = { ...target, href: '/settings/cameras', pages: ['/settings/cameras'] };
    const writer = writerFor(server, { lifetime: () => page, writeSession: () => session, target: order });
    const save = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    expect(session.pendingAt('/settings/cameras')).not.toBeNull();
    expect(session.pendingAt('/settings/cameras/other')).toBeNull();
    release();
    await save;
  });

  it.each([false, true])('handles an already sent write during an access check (demoted: %s)', async (demoted) => {
    const phase = writable({ phase: 'signed-in' });
    const access = writable('current');
    const recorder = writable({ session: { role: 'admin' } });
    const state = settingsWrites({
      subscribe: phase.subscribe, access, recorder, signInGeneration: () => 1, onSignedOut: () => () => {},
    } as unknown as SessionStore);
    const { server, page, release } = setup();
    const signals: AbortSignal[] = [];
    server.next = refused;
    const writer = writerFor(server, { lifetime: () => page, writeSession: state.current, target, onSignal: (signal) => signals.push(signal) });
    const writing = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    access.set('checking');
    expect(signals[0].aborted).toBe(false);
    page.end();
    if (demoted) {
      recorder.set({ session: { role: 'viewer' } });
      access.set('current');
    }
    expect(signals[0].aborted).toBe(demoted);
    release();
    await writing;
    expect(get(state.notices)).toHaveLength(demoted ? 0 : 1);
  });

  it('lets a sent write finish after the page closes and suppresses its progress', async () => {
    const { server, page, writer, release, signals } = setup();
    const progress = vi.fn();
    const save = writer.save(writer.begin(), keepChange(14), progress);
    await sent(server, 1);
    page.end();
    expect(signals[0]?.aborted).toBe(false);
    await expect(Promise.race([save.then(() => 'settled'), new Promise((done) => setTimeout(() => done('held'), 20))]))
      .resolves.toBe('held');
    release();
    expect(await save).toEqual({ kind: 'stopped' });
    expect(writer.item?.version).toBe(4);
    expect(progress).not.toHaveBeenCalled();
  });

  it('stops a sent write immediately when the session ends', async () => {
    const { server, session, writer, release, signals } = setup();
    const save = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    session.life.end();
    expect(signals[0]?.aborted).toBe(true);
    expect(await save).toEqual({ kind: 'stopped' });
    expect(writer.item?.version).toBe(3);
    release();
  });

  it('reads once after an unclear answer to a write whose page closed', async () => {
    const { server, page, writer, release } = setup();
    server.next = dropped;
    const read = vi.spyOn(server, 'read');
    const save = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    page.end();
    release();
    await save;
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('lets a second writer read from the saved mirror version before it edits the same item', async () => {
    const { server, page, release, notices } = setup();
    const mirror = writable(server.item);
    const session = new WriteSession(notices, () => true, {
      caughtUp: (_, version) => get(mirror).version >= Number(version),
      subscribe: (check) => mirror.subscribe(check),
    });
    const writer = writerFor(server, { lifetime: () => page, writeSession: () => session, target });
    const save = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    page.end();
    const ready = vi.fn();
    const wait = session.pendingAt(target.href)!.then(ready);
    release();
    await save;
    expect(ready).not.toHaveBeenCalled();
    mirror.set(server.item);
    await wait;
    const second = writerFor(server, { writeSession: () => session, target });
    expect(second.begin().version).toBe(4);
    expect((await second.save(second.begin(), keepChange(20))).kind).toBe('saved');
    expect(server.puts.map((put) => put.version)).toEqual([3, 4]);
  });

  it.each([false, true])('reports an off-page refusal once and a success never (refused: %s)', async (fails) => {
    const { server, page, writer, release, notices } = setup();
    if (fails) server.next = refused;
    const save = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    page.end();
    release();
    await save;
    expect(notices).toHaveBeenCalledTimes(fails ? 1 : 0);
    if (fails) expect(notices).toHaveBeenCalledWith(target);
  });
});

describe('replace', () => {
  it('saves from the baseline with its version, and takes the item the server returned', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const outcome = await writer.save(writer.begin(), nameChange('  Gate west  '));
    expect(server.puts).toEqual([{ version: 3, value: { ...cameraPut, name: '  Gate west  ' } }]);
    expect(outcome).toEqual({ kind: 'saved', item: { version: 4, value: { ...cameraPut, name: 'Gate west' } } });
    expect(writer.shown?.value.name).toBe('Gate west');
  });

  it('an untouched field changed elsewhere: the change is applied to the current item and resent once, with nothing shown', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere((value) => ({ ...value, name: 'Renamed elsewhere' }));
    const outcome = await writer.save(baseline, keepChange(14));
    expect(server.puts.map((put) => put.version)).toEqual([3, 4]);
    // The resend keeps the other device's name and carries this change.
    expect(server.puts[1].value.name).toBe('Renamed elsewhere');
    expect(keep(server.puts[1].value)).toBe(14 * DAY_US);
    expect(outcome.kind).toBe('saved');
    expect(outcomeLine(outcome, { say: daysOf, shown: server.item.value })).toBeNull();
  });

  it('a touched field changed elsewhere: not made, with the amber line and Change to', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere(withKeep(60));
    const outcome = await writer.save(baseline, keepChange(14));
    expect(server.puts).toHaveLength(1);
    expect(outcome.kind).toBe('conflict');
    expect(keep(server.item.value)).toBe(60 * DAY_US);
    expect(outcomeLine(outcome, { say: daysOf, shown: server.item.value })).toEqual({
      tone: 'slow',
      text: 'Changed on another device a moment ago, to 60 days, so your change to 14 days wasn’t made.',
      action: { label: 'Change to 14 days', kind: 'change-to' },
    });
  });

  it('a recording leaf of the other stream, or another key, changing elsewhere is not a conflict', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere((value) => ({ ...value, settings: { main: value.settings?.main ?? [], sub: [{ key: 'max_age_us', value: 7 * DAY_US }] } }));
    expect((await writer.save(baseline, keepChange(14))).kind).toBe('saved');
    expect(server.item.value.settings?.sub).toEqual([{ key: 'max_age_us', value: 7 * DAY_US }]);
  });

  it('the 412 uses the mirror’s item when it is newer than what was sent, without a read', async () => {
    const server = new FakeServer();
    let reads = 0;
    const read = server.read;
    server.read = async () => { reads++; return read(); };
    const writer = writerFor(server, { mirrored: () => clone(server.item) });
    const baseline = writer.begin();
    server.elsewhere(withKeep(60));
    expect((await writer.save(baseline, keepChange(14))).kind).toBe('conflict');
    expect(reads).toBe(0);
  });

  it('a second 412 after the resend is a conflict, not a loop', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere((value) => ({ ...value, name: 'One' }));
    const write = server.write;
    server.write = async (value, version) => {
      server.elsewhere((current) => ({ ...current, enabled: !current.enabled }));
      return write(value, version);
    };
    const outcome = await writer.save(baseline, keepChange(14));
    expect(server.puts).toHaveLength(2);
    expect(outcome.kind).toBe('conflict');
  });

  it('a change queued behind a write is rebased on the item the server returned', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    let release!: () => void;
    server.hold = new Promise((done) => { release = done; });
    const first = writer.save(writer.begin(), nameChange(' Gate east '));
    // The second edit starts while the first is out: it sees the name as the person set it.
    const second = writer.save(writer.begin(), keepChange(14));
    expect(writer.busy).toBe(true);
    expect(writer.shown?.value.name).toBe(' Gate east ');
    server.hold = null;
    release();
    expect((await first).kind).toBe('saved');
    expect((await second).kind).toBe('saved');
    // Sent with the returned item's version, on the returned (trimmed) value, without a 412 first.
    expect(server.puts.map((put) => put.version)).toEqual([3, 4]);
    expect(server.puts[1].value.name).toBe('Gate east');
    expect(server.item).toMatchObject({ version: 5, value: { name: 'Gate east' } });
  });

  it('a field the person set with their own write still out counts as seen as the server returned it', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    let release!: () => void;
    server.hold = new Promise((done) => { release = done; });
    const first = writer.save(writer.begin(), nameChange(' Gate east '));
    const second = writer.save(writer.begin(), nameChange('Gate east 2'));
    server.hold = null;
    release();
    await first;
    // The server trimmed the first name; the second edit was made over the person's own name, so it goes on.
    expect(await second).toMatchObject({ kind: 'saved', item: { version: 5, value: { name: 'Gate east 2' } } });
    expect(server.puts.map((put) => put.version)).toEqual([3, 4]);
  });

  it('a change queued behind a write becomes a conflict when another device changed what it touches in between', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const release = holdAnswer(server);
    const first = writer.save(writer.begin(), nameChange('Gate east'));
    const second = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    // Another admin changes retention on top of the rename, and the mirror delivers it.
    server.elsewhere(withKeep(60));
    writer.observe(clone(server.item));
    release();
    expect((await first).kind).toBe('saved');
    expect(await second).toMatchObject({ kind: 'conflict', moved: [leafKey('main', 'max_age_us')] });
    expect(server.puts).toHaveLength(1);
  });

  it('a mirror change while an edit is open never moves its baseline', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere(withKeep(60));
    // The page sees the other device's value (the mirror), and an edit already open keeps what it began from.
    writer.observe(clone(server.item));
    expect(baseline).toMatchObject({ version: 3, value: cameraPut, seen: cameraPut });
    const outcome = await writer.save(baseline, keepChange(14));
    // The newest item already shows the touched field moved: nothing is sent.
    expect(server.puts).toHaveLength(0);
    expect(outcome.kind).toBe('conflict');
    // A new edit begins from what the page sees now.
    expect(writer.begin().version).toBe(4);
  });

  it('an unclear PUT shows what the server has now, never who made it', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    server.next = () => {
      // The write committed, then the answer was lost.
      server.item = { version: 4, value: withKeep(14)(clone(server.item.value)) };
      return dropped();
    };
    const outcome = await writer.save(writer.begin(), keepChange(14));
    expect(outcome).toEqual({ kind: 'unclear', observed: { version: 4, value: withKeep(14)(clone(cameraPut) as Camera) } });
    expect(outcomeLine(outcome, { say: daysOf, shown: cameraPut as Camera })).toEqual({
      tone: 'bad', text: 'Couldn’t confirm the change. The server now has 14 days.',
    });
  });

  it('a 5xx after sending is unclear too; when the item can’t be read, the line says only that', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    server.next = () => fail(503, { code: 'unavailable', message: 'Busy.' });
    server.read = async () => dropped();
    const outcome = await writer.save(writer.begin(), keepChange(14));
    expect(outcome).toEqual({ kind: 'unclear', observed: null });
    expect(outcomeLine(outcome, { say: daysOf, shown: cameraPut as Camera })?.text).toBe('Couldn’t confirm the change.');
  });

  it('no answer within 10 s is unclear, and is read again', async () => {
    vi.useFakeTimers();
    const server = new FakeServer();
    const writer = writerFor(server);
    server.write = () => new Promise(() => {});
    const outcome = writer.save(writer.begin(), keepChange(14));
    let settled = false;
    void outcome.then(() => { settled = true; });
    await vi.advanceTimersByTimeAsync(UNCLEAR_MS - 1);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(await outcome).toEqual({ kind: 'unclear', observed: { version: 3, value: cameraPut } });
  });

  it('a refusal shows the server’s reason when the client knows the code, otherwise the value it still has, with Try Again', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    server.next = () => fail(409, { code: 'last_admin', message: 'At least one admin.' });
    const refused = await writer.save(writer.begin(), keepChange(14));
    expect(outcomeLine(refused, { say: daysOf, shown: withKeep(30)(cameraPut as Camera) })).toEqual({ tone: 'bad', text: 'Someone has to stay an admin of this server.' });
    server.next = () => fail(422, { code: 'invalid_value', message: 'Too long.' });
    const other = await writer.save(writer.begin(), keepChange(14));
    expect(outcomeLine(other, { say: daysOf, shown: withKeep(30)(cameraPut as Camera) })).toEqual({
      tone: 'bad', text: 'The server didn’t accept this change, so this is still 30 days.', action: { label: 'Try Again', kind: 'try-again' },
    });
  });

  it('a 403 asks the session to check access, and is not taken as demotion by itself', async () => {
    const server = new FakeServer();
    const forbidden = vi.fn();
    const writer = writerFor(server, { forbidden });
    server.next = () => fail(403, { code: 'forbidden', message: 'No.' });
    const outcome = await writer.save(writer.begin(), keepChange(14));
    expect(outcome).toEqual({ kind: 'forbidden' });
    expect(forbidden).toHaveBeenCalledTimes(1);
    expect(outcomeLine(outcome, { say: daysOf, shown: cameraPut as Camera })).toBeNull();
  });

  it('a refusal for want of a full sign-in is no loss of access: the page and its drafts stay', async () => {
    const server = new FakeServer();
    const forbidden = vi.fn();
    const writer = writerFor(server, { forbidden });
    server.next = () => fail(403, { code: 'forbidden', message: 'To change this, sign in with your password.', reason: 'full_sign_in_required' });
    expect(await writer.save(writer.begin(), keepChange(14))).toEqual({
      kind: 'refused', status: 403, code: 'forbidden', message: 'To change this, sign in with your password.', reason: 'full_sign_in_required',
    });
    expect(forbidden).not.toHaveBeenCalled();
  });

  it('while the server isn’t answering nothing is sent and nothing is queued', async () => {
    const server = new FakeServer();
    const writer = writerFor(server, { connected: () => false });
    expect(await writer.save(writer.begin(), keepChange(14))).toEqual({ kind: 'offline' });
    expect(server.puts).toHaveLength(0);
    expect(writer.busy).toBe(false);
  });
});

describe('optimistic values never go into a PUT', () => {
  it('a rename held at v3→v4, the mirror delivering v5 with retention changed, a second edit to a third field: sent on v5, keeping v5’s retention', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const release = holdAnswer(server);
    const rename = writer.save(writer.begin(), nameChange('Gate east'));
    await sent(server, 1);
    // Another admin shortens retention on top of the rename; the mirror delivers v5 before the rename's answer.
    server.elsewhere(withKeep(7));
    writer.observe(clone(server.item));
    expect(writer.shown).toMatchObject({ version: 5, value: { name: 'Gate east' } });
    // The second edit, to a third field, while the rename's answer is still out.
    const second = writer.save(writer.begin(), enabledChange(false));
    release();
    expect((await rename).kind).toBe('saved');
    expect(await second).toMatchObject({ kind: 'saved', item: { version: 6 } });
    // If-Match is the version of the value the PUT was built from, and that value has the other admin's retention.
    expect(server.puts.map((put) => put.version)).toEqual([3, 5]);
    expect(server.puts[1].value).toMatchObject({ name: 'Gate east', enabled: false });
    expect(keep(server.puts[1].value)).toBe(7 * DAY_US);
    expect(keep(server.item.value)).toBe(7 * DAY_US);
  });

  it('the same, with the mirror’s change touching the second edit’s field: a conflict, and nothing more sent', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const release = holdAnswer(server);
    const rename = writer.save(writer.begin(), nameChange('Gate east'));
    await sent(server, 1);
    // The second edit (retention) begins while the rename's answer is out...
    const second = writer.save(writer.begin(), keepChange(14));
    // ...and another admin changes retention too; the mirror delivers it before the rename's answer.
    server.elsewhere(withKeep(7));
    writer.observe(clone(server.item));
    release();
    expect((await rename).kind).toBe('saved');
    expect(await second).toMatchObject({ kind: 'conflict', current: { version: 5 }, moved: [leafKey('main', 'max_age_us')] });
    expect(server.puts).toHaveLength(1);
    expect(keep(server.item.value)).toBe(7 * DAY_US);
  });
});

describe('a writer belongs to a lifetime', () => {
  it('demotion while a PUT is out: the queued edit is never sent, the late answer is ignored, and what was shown goes', async () => {
    const server = new FakeServer();
    const life = new Lifetime();
    const writer = writerFor(server, { lifetime: () => life });
    const release = holdAnswer(server);
    const first = writer.save(writer.begin(), nameChange('Gate east'));
    const second = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    life.end();
    release();
    expect(await first).toEqual({ kind: 'stopped' });
    expect(await second).toEqual({ kind: 'stopped' });
    expect(server.puts).toHaveLength(1);
    expect(writer.busy).toBe(false);
    // The late answer (v4) is not taken in.
    expect(writer.item?.version).toBe(3);
    // A writer whose lifetime ended accepts nothing more.
    expect(await writer.save(writer.begin(), keepChange(14))).toEqual({ kind: 'stopped' });
  });

  it('the socket dropping while a PUT is out: the queued edit is not sent', async () => {
    const server = new FakeServer();
    let connected = true;
    const writer = writerFor(server, { connected: () => connected });
    const release = holdAnswer(server);
    const first = writer.save(writer.begin(), nameChange('Gate east'));
    const second = writer.save(writer.begin(), keepChange(14));
    await sent(server, 1);
    connected = false;
    release();
    expect((await first).kind).toBe('saved');
    expect(await second).toEqual({ kind: 'offline' });
    expect(server.puts).toHaveLength(1);
  });

  it('access being checked: a 412’s resend is not sent', async () => {
    const server = new FakeServer();
    let allowed = true;
    const writer = writerFor(server, { allowed: () => allowed });
    const baseline = writer.begin();
    server.elsewhere((value) => ({ ...value, name: 'Renamed elsewhere' }));
    const write = server.write;
    server.write = async (value, version) => {
      const answer = await write(value, version);
      allowed = false;
      return answer;
    };
    expect(await writer.save(baseline, keepChange(14))).toEqual({ kind: 'stopped' });
    expect(server.puts).toHaveLength(1);
  });

  it('an action’s repeat after a lost answer is not sent once the lifetime ended', async () => {
    const life = new Lifetime();
    const keys: string[] = [];
    const outcome = await action({ connected: () => true, lifetime: () => life }, async (key) => {
      keys.push(key);
      life.end();
      return dropped();
    });
    expect(outcome).toEqual({ kind: 'stopped' });
    expect(keys).toHaveLength(1);
  });
});

describe('forms and write-only values always review a 412', () => {
  it('a change that replaces a write-only value: a 412 from a change elsewhere it can’t compare is reviewed, not resent', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    // Another admin replaced the receiver's secret: nothing public to compare (here, an untouched field moves).
    server.elsewhere((value) => ({ ...value, credential_id: '00000000-0000-4000-8000-0000000000ff' }));
    const receiver: Change<Camera> = { fields: ['name'], review: true, apply: (value) => ({ ...value, name: 'Receiver' }) };
    const outcome = await writer.save(baseline, receiver);
    expect(outcome).toMatchObject({ kind: 'review', current: { version: 4 } });
    expect(server.puts).toHaveLength(1);
    expect(outlineOf(outcome)).toEqual({ tone: 'slow', text: 'Changed on another device while you were editing.', action: { label: 'Review Changes', kind: 'review' } });
  });

  it('a form save after a grant changed elsewhere goes to review, and “yours” for a field changed only there is applied', async () => {
    type User = typeof userItem.value;
    const setField = (value: User, key: string, field: unknown): User => {
      const grant = /^grants\.(.+)$/.exec(key);
      if (grant) return { ...value, grants: [...value.grants.filter((g) => g.camera_id !== grant[1]), ...(field ? [field as User['grants'][number]] : [])] };
      return { ...value, [key]: field };
    };
    const camera = userItem.value.grants[0].camera_id;
    let item: Item<User> = { version: 1, value: clone(userItem.value) };
    const puts: number[] = [];
    const writer = new ItemWriter<User>({
      read: async () => ok(clone(item)),
      write: async (value, version) => {
        puts.push(version);
        if (version !== item.version) return fail(412, { ...conflictBody, current_version: item.version });
        item = { version: item.version + 1, value: clone(value) };
        return ok(clone(item));
      },
      fields: settingsFields as (v: User, k: string) => unknown,
    }, { connected: () => true }, clone(item));
    const draft = new FormDraft<User>(writer.begin(), ['name', 'role', grantKey(camera)], settingsFields as (v: User, k: string) => unknown, setField);
    draft.edit('name', 'Sam');
    item = { version: 2, value: { ...item.value, grants: [] } };
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('review');
    expect(puts).toEqual([1]);
    if (outcome.kind !== 'review') return;
    expect(draft.review(outcome.current).map((field) => field.key)).toEqual([grantKey(camera)]);
    draft.resolve(outcome.current, { [grantKey(camera)]: 'yours' });
    expect(draft.draft).toEqual({ ...item.value, name: 'Sam', grants: userItem.value.grants });
    expect(draft.edited).toEqual(['name', grantKey(camera)]);
    writer.observe(outcome.current);
    expect(await writer.save(draft.baseline, draft.change())).toMatchObject({ kind: 'saved', item: { version: 3 } });
    expect(item.value).toEqual({ ...userItem.value, name: 'Sam' });
  });
});

describe('dependencies are checked before sending', () => {
  const confirmed = (impact: unknown, figures: () => Result<unknown>) => ({ impact, check: async () => figures() });

  it('the preset moved and the figures differ now: asks again with the new figures, and nothing is sent', async () => {
    const server = new FakeServer();
    let preset = 1;
    const writer = writerFor(server, { deps: () => ({ preset }) });
    const baseline = writer.begin({ preset: 1 });
    preset = 2;
    const outcome = await writer.save(baseline, { ...keepChange(14), confirmed: confirmed({ hours: 300 }, () => ok({ hours: 420 })) });
    expect(outcome).toEqual({ kind: 'reconfirm', impact: { hours: 420 }, deps: { preset: 2 } });
    expect(server.puts).toHaveLength(0);
    expect(outlineOf(outcome)?.action).toEqual({ label: 'Check Again', kind: 'check-again' });
  });

  it('the preset moved but the figures are the same: sent', async () => {
    const server = new FakeServer();
    let preset = 1;
    const writer = writerFor(server, { deps: () => ({ preset }) });
    const baseline = writer.begin({ preset: 1 });
    preset = 2;
    expect((await writer.save(baseline, { ...keepChange(14), confirmed: confirmed({ hours: 300 }, () => ok({ hours: 300 })) })).kind).toBe('saved');
  });

  it('the preset moving before a 412’s resend is checked too', async () => {
    const server = new FakeServer();
    let preset = 1;
    const writer = writerFor(server, { deps: () => ({ preset }) });
    const baseline = writer.begin({ preset: 1 });
    server.elsewhere((value) => ({ ...value, name: 'Renamed elsewhere' }));
    const write = server.write;
    server.write = async (value, version) => {
      preset = 2;
      return write(value, version);
    };
    const outcome = await writer.save(baseline, { ...keepChange(14), confirmed: confirmed({ hours: 300 }, () => ok({ hours: 420 })) });
    expect(outcome).toEqual({ kind: 'reconfirm', impact: { hours: 420 }, deps: { preset: 2 } });
    expect(server.puts).toHaveLength(1);
  });
});

describe('a row hears each state as it happens', () => {
  it('saving after a second, unclear at 10 s before the follow-up read settles, and the read’s result once the socket is back', async () => {
    vi.useFakeTimers();
    const server = new FakeServer();
    let reconnected: (() => void) | null = null;
    const writer = writerFor(server, { reconnected: (run) => { reconnected = run; return () => { reconnected = null; }; } });
    server.write = () => new Promise(() => {});
    let readFails = true;
    let holdRead!: () => void;
    const reads: Promise<void>[] = [new Promise((done) => { holdRead = done; })];
    server.read = async () => {
      await reads.shift();
      return readFails ? dropped() : ok(clone(server.item));
    };
    const steps: string[] = [];
    const outcome = writer.save(writer.begin(), keepChange(14), (step) => steps.push(step.kind));
    let settled = false;
    void outcome.then(() => { settled = true; });
    await vi.advanceTimersByTimeAsync(SLOW_MS);
    expect(steps).toEqual(['saving']);
    await vi.advanceTimersByTimeAsync(UNCLEAR_MS - SLOW_MS);
    // Unclear at once, while the read is still held.
    expect(steps).toEqual(['saving', 'unclear']);
    expect(settled).toBe(false);
    holdRead();
    expect(await outcome).toEqual({ kind: 'unclear', observed: null });
    expect(writer.unsettled).toBe(true);
    readFails = false;
    reconnected!();
    await vi.advanceTimersByTimeAsync(0);
    expect(steps).toEqual(['saving', 'unclear', 'read']);
    expect(writer.unsettled).toBe(false);
    expect(reconnected).toBeNull();
  });

  it('a network error says unclear at once, before the read', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    server.next = () => dropped();
    let holdRead!: () => void;
    const held = new Promise<void>((done) => { holdRead = done; });
    const read = server.read;
    server.read = async () => { await held; return read(); };
    const steps: string[] = [];
    const outcome = writer.save(writer.begin(), keepChange(14), (step: Progress<Camera>) => steps.push(step.kind));
    await vi.waitFor(() => expect(steps).toEqual(['unclear']));
    holdRead();
    expect((await outcome).kind).toBe('unclear');
  });

  it('no reconciliation after the lifetime ends', async () => {
    const server = new FakeServer();
    const life = new Lifetime();
    let reconnected: (() => void) | null = null;
    const writer = writerFor(server, { lifetime: () => life, reconnected: (run) => { reconnected = run; return () => { reconnected = null; }; } });
    server.next = () => dropped();
    server.read = async () => dropped();
    expect((await writer.save(writer.begin(), keepChange(14))).kind).toBe('unclear');
    expect(reconnected).not.toBeNull();
    life.end();
    expect(reconnected).toBeNull();
    expect(writer.unsettled).toBe(false);
  });
});

describe('delete', () => {
  it('a 412 without current_version: read, and when it is gone, "Already deleted on another device."', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.removed = true;
    const outcome = await writer.remove(baseline);
    expect(outcome).toEqual({ kind: 'gone' });
    expect(outcomeLine(outcome, { say: daysOf, shown: cameraPut as Camera })?.text).toBe('Already deleted on another device.');
  });

  it('a 412 without current_version is read even when the mirror still has an old copy: gone, and the writer forgets the item', async () => {
    const server = new FakeServer();
    const stale = clone(server.item);
    const writer = writerFor(server, { mirrored: () => ({ ...stale, version: 9 }) });
    const baseline = writer.begin();
    server.removed = true;
    expect(await writer.remove(baseline)).toEqual({ kind: 'gone' });
    expect(writer.item).toBeNull();
  });

  it('a deletion this writer made says “Deleted.”, not “Already deleted on another device.”', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const outcome = await writer.remove(writer.begin());
    expect(outcome).toEqual({ kind: 'deleted' });
    expect(writer.item).toBeNull();
    expect(outlineOf(outcome)).toEqual({ tone: 'info', text: 'Deleted.' });
  });

  it('a 412 for an item changed elsewhere shows the current item with the conflict line', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere((value) => ({ ...value, name: 'Changed' }));
    const outcome = await writer.remove(baseline);
    expect(outcome.kind).toBe('conflict');
    expect(outcome.kind === 'conflict' && outcome.current?.value.name).toBe('Changed');
    expect(server.removed).toBe(false);
  });
});

describe('actions', () => {
  const context = { connected: () => true };

  it('an action repeated after a lost answer carries the same key, and gets the first outcome replayed', async () => {
    const keys: string[] = [];
    let committed: string | null = null;
    const outcome = await action(context, async (key) => {
      keys.push(key);
      if (!committed) {
        committed = key;
        return dropped();
      }
      return key === committed ? ok({ receipt: 'restart-1' }, 202) : fail(409, { code: 'idempotency_mismatch', message: 'Different key.' });
    });
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
    expect(outcome).toEqual({ kind: 'done', value: { receipt: 'restart-1' } });
  });

  it('an action still unanswered after its repeat is unclear', async () => {
    const outcome = await action(context, async () => dropped());
    expect(outcome).toEqual({ kind: 'unclear', observed: null, invocation: expect.any(Invocation) });
  });

  it('an unclear action returns its invocation, and asking again about it uses its key, never a new one', async () => {
    const keys: string[] = [];
    const first = await action(context, async (key) => { keys.push(key); return dropped(); });
    expect(first.kind).toBe('unclear');
    const resume = first.kind === 'unclear' ? first.invocation : undefined;
    const again = await action(context, async (used) => { keys.push(used); return ok({ receipt: 'test-1' }); }, { resume });
    expect(again).toEqual({ kind: 'done', value: { receipt: 'test-1' } });
    expect(keys).toHaveLength(3);
    expect(new Set(keys).size).toBe(1);
  });

  it('a 409 conflict on a replay while the first send still runs is pending with the key, not refused', async () => {
    let calls = 0;
    const outcome = await action(context, async () => (++calls === 1 ? dropped() : fail(409, { code: 'conflict', message: 'Still running.' })),
      { stillRunning: (failure) => failure.kind === 'api' && failure.status === 409 && failure.error.code === 'conflict' });
    expect(outcome).toEqual({ kind: 'pending', invocation: expect.any(Invocation) });
    expect(actionLine(outcome, String)).toEqual({ tone: 'slow', text: 'The server is still doing this.' });
  });

  it('a 429 or other “try later” on a same-key replay leaves the invocation unresolved, never refused; only a new action gets a new key', async () => {
    const keys: string[] = [];
    const answers: (() => Result<unknown>)[] = [
      () => dropped(),
      () => fail(429, { code: 'rate_limited', message: 'Slow down.' }),
      () => fail(503, { code: 'unavailable', message: 'Busy.' }),
      () => ok({ receipt: 'test-1' }),
    ];
    const send = async (key: string) => { keys.push(key); return answers.shift()!(); };
    // The first send gets no answer; its automatic replay is told to try later.
    const first = await action(context, send);
    expect(first).toEqual({ kind: 'unclear', observed: null, invocation: expect.any(Invocation) });
    const resume = first.kind === 'unclear' ? first.invocation : undefined;
    // Asked again with the same key, told to try later again: still unresolved, the same invocation.
    const second = await action(context, send, { resume });
    expect(second).toEqual({ kind: 'unclear', observed: null, invocation: resume });
    expect(await action(context, send, { resume })).toEqual({ kind: 'done', value: { receipt: 'test-1' } });
    expect(new Set(keys).size).toBe(1);
    expect(keys).toHaveLength(4);
    // "Make another": a new action, with a new key.
    await action(context, async (key) => { keys.push(key); return ok({}); });
    expect(new Set(keys).size).toBe(2);
  });

  it('a secret-issuing action repeated with its key after a lost answer says it was issued already', async () => {
    let issued = false;
    const outcome = await issue(context, async () => {
      if (!issued) {
        issued = true;
        return dropped();
      }
      return fail(409, { code: 'already_issued', message: 'Issued.' });
    });
    expect(outcome).toEqual({ kind: 'already-issued' });
  });

  it('create: a 412 means the ID exists, and it is read', async () => {
    const server = new FakeServer();
    const outcome = await create(context, { put: async () => fail<Item<Camera>>(412, { code: 'conflict', message: 'Exists.' }), read: server.read });
    expect(outcome).toEqual({ kind: 'exists', value: { version: 3, value: cameraPut } });
  });

  it('create: an unclear answer shows what the server has under the new ID, or that nothing is there', async () => {
    const server = new FakeServer();
    expect(await create(context, { put: async () => dropped<Item<Camera>>(), read: server.read })).toEqual({ kind: 'unclear', observed: { version: 3, value: cameraPut } });
    server.removed = true;
    expect(await create(context, { put: async () => dropped<Item<Camera>>(), read: server.read })).toEqual({ kind: 'unclear', observed: 'gone' });
  });

  it('revoke: safe to repeat, and 404 means it is gone', async () => {
    let calls = 0;
    expect(await revoke(context, async () => (++calls === 1 ? dropped() : fail(404, { code: 'not_found', message: 'Gone.' })))).toEqual({ kind: 'gone' });
    expect(calls).toBe(2);
  });
});

describe('forms', () => {
  type User = typeof userItem.value;
  const setField = (value: User, key: string, field: unknown): User => {
    const grant = /^grants\.(.+)$/.exec(key);
    if (grant) return { ...value, grants: [...value.grants.filter((g) => g.camera_id !== grant[1]), ...(field ? [field as User['grants'][number]] : [])] };
    return { ...value, [key]: field };
  };
  const camera = userItem.value.grants[0].camera_id;
  const fields = ['name', 'role', grantKey(camera)];

  it('a draft is built from the baseline, and Save sends only what was edited, onto the item it is sent against', () => {
    const draft = new FormDraft<User>({ version: userItem.version, value: userItem.value }, fields, settingsFields as (v: User, k: string) => unknown, setField);
    expect(draft.dirty).toBe(false);
    draft.edit('name', 'Sam');
    expect(draft.edited).toEqual(['name']);
    const current = { ...userItem.value, role: 'admin' };
    expect(draft.change().apply(current)).toEqual({ ...current, name: 'Sam' });
  });

  it('a change elsewhere is reviewed field by field as theirs and yours, secrets left out', () => {
    const draft = new FormDraft<User>({ version: 1, value: userItem.value }, fields, settingsFields as (v: User, k: string) => unknown, setField, ['role']);
    draft.edit('name', 'Sam');
    const current: Item<User> = { version: 2, value: { ...userItem.value, name: 'Samuel', role: 'admin', grants: [{ camera_id: camera, live: true, playback: false }] } };
    expect(draft.changedElsewhere(current)).toEqual(['name', grantKey(camera)]);
    expect(draft.review(current)).toEqual([
      { key: 'name', theirs: 'Samuel', yours: 'Sam' },
      { key: grantKey(camera), theirs: { camera_id: camera, live: true, playback: false }, yours: userItem.value.grants[0] },
    ]);
    draft.resolve(current, { name: 'yours' });
    expect(draft.baseline.version).toBe(2);
    expect(draft.draft).toEqual({ ...current.value, name: 'Sam' });
  });
});

describe('fields and words', () => {
  it('names recording leaves by stream and key, grants by camera ID, anything else by its path', () => {
    expect(settingsFields(cameraPut, leafKey('main', 'max_age_us'))).toBe(2_592_000_000_000);
    expect(settingsFields(cameraPut, leafKey('sub', 'max_age_us'))).toBeUndefined();
    expect(settingsFields(userItem.value, grantKey(userItem.value.grants[0].camera_id))).toEqual(userItem.value.grants[0]);
    expect(pathField(cameraPut, 'management.driver')).toBe('onvif');
  });

  it('title-cases a value for its button', () => {
    expect(titleCase('main and sub all the time')).toBe('Main And Sub All The Time');
    expect(titleCase('until space is needed')).toBe('Until Space Is Needed');
  });

  it('a unit after a number keeps its case on a button', () => {
    expect(titleCase('14 days')).toBe('14 days');
    expect(titleCase('9 s')).toBe('9 s');
    expect(titleCase('1.5 Mbit/s')).toBe('1.5 Mbit/s');
    expect(titleCase('1 day')).toBe('1 day');
    expect(titleCase('75%')).toBe('75%');
    expect(titleCase('12 s on the main stream')).toBe('12 s On The Main Stream');
  });
});

describe('work is bound to its lifetime', () => {
  it('nothing is sent once the lifetime ended, not even a read', async () => {
    const life = new Lifetime();
    life.end();
    let calls = 0;
    expect(await answered(async () => { calls++; return ok(1); }, UNCLEAR_MS, life.signal)).toMatchObject({ ok: false, kind: 'network' });
    expect(calls).toBe(0);
  });
});

describe('figures hold only for the versions that produced them', () => {
  it('v1 → v2, the figures read held while the preset moves to v3, then v2’s unchanged figures: read again for v3, and nothing sent', async () => {
    const server = new FakeServer();
    let preset = 1;
    const writer = writerFor(server, { deps: () => ({ preset }) });
    const baseline = writer.begin({ preset: 1 });
    preset = 2;
    const reads: string[] = [];
    let releaseFirst!: () => void;
    const firstHeld = new Promise<void>((done) => { releaseFirst = done; });
    const check = async () => {
      reads.push(`v${preset}`);
      if (reads.length === 1) {
        await firstHeld;
        return ok({ hours: 300 });
      }
      return ok({ hours: 500 });
    };
    const outcome = writer.save(baseline, { ...keepChange(14), confirmed: { impact: { hours: 300 }, check } });
    await vi.waitFor(() => expect(reads).toHaveLength(1));
    preset = 3;
    releaseFirst();
    expect(await outcome).toEqual({ kind: 'reconfirm', impact: { hours: 500 }, deps: { preset: 3 } });
    expect(reads).toEqual(['v2', 'v3']);
    expect(server.puts).toHaveLength(0);
  });

  it('a dependency taken out of the map, or added to it, reads the figures again', async () => {
    for (const now of [{}, { preset: 1, schedule: 4 }] as Record<string, number>[]) {
      const server = new FakeServer();
      let deps: Record<string, number> = { preset: 1 };
      const writer = writerFor(server, { deps: () => deps });
      const baseline = writer.begin({ preset: 1 });
      deps = now;
      const outcome = await writer.save(baseline, { ...keepChange(14), confirmed: { impact: { hours: 300 }, check: async () => ok({ hours: 420 }) } });
      expect(outcome).toEqual({ kind: 'reconfirm', impact: { hours: 420 }, deps: now });
      expect(server.puts).toHaveLength(0);
    }
  });

  it('a failed figures read sends nothing and says the figures couldn’t be checked, with Check Again', async () => {
    const server = new FakeServer();
    let preset = 1;
    const writer = writerFor(server, { deps: () => ({ preset }) });
    const baseline = writer.begin({ preset: 1 });
    preset = 2;
    const outcome = await writer.save(baseline, { ...keepChange(14), confirmed: { impact: { hours: 300 }, check: async () => dropped() } });
    expect(outcome).toEqual({ kind: 'reconfirm', impact: null });
    expect(server.puts).toHaveLength(0);
    expect(outlineOf(outcome)).toEqual({ tone: 'slow', text: 'Couldn’t check what this changes.', action: { label: 'Check Again', kind: 'check-again' } });
  });

  it('a confirmation records the versions its figures came from: confirmed again at v2, it is sent at v2 without reading', async () => {
    const server = new FakeServer();
    const writer = writerFor(server, { deps: () => ({ preset: 2 }) });
    const baseline = writer.begin({ preset: 1 });
    let reads = 0;
    const outcome = await writer.save(baseline, {
      ...keepChange(14), confirmed: { impact: { hours: 420 }, deps: { preset: 2 }, check: async () => { reads++; return ok({ hours: 999 }); } },
    });
    expect(outcome.kind).toBe('saved');
    expect(reads).toBe(0);
  });
});

describe('an unresolved action’s key belongs to its invocation', () => {
  it('the key isn’t handed out, and asking again under a new sign-in sends nothing', async () => {
    const first = new Lifetime();
    let life = first;
    const context: EngineContext = { connected: () => true, lifetime: () => life };
    const keys: string[] = [];
    const unclear = await action(context, async (key) => { keys.push(key); return dropped(); });
    expect(unclear.kind).toBe('unclear');
    expect(keys).toHaveLength(2);
    expect(JSON.stringify(unclear)).not.toContain(keys[0]);
    first.end();
    life = new Lifetime();
    const held = unclear as unknown as { invocation?: Invocation; key?: string };
    const again = await action(context, async (key) => { keys.push(key); return ok({ receipt: 'test-1' }); },
      { resume: held.invocation, key: held.key } as never);
    expect(again).toEqual({ kind: 'stopped' });
    expect(keys).toHaveLength(2);
  });
});

describe('review takes precedence over the conflict line', () => {
  const renamed = (value: Camera) => ({ ...value, name: 'Renamed elsewhere' });
  const reviewedRename: Change<Camera> = { fields: ['name'], review: true, apply: (value) => ({ ...value, name: 'Mine' }) };

  it('412 first: a review-required rename after another admin renamed it is reviewed, not “Change to…”', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const baseline = writer.begin();
    server.elsewhere(renamed);
    const outcome = await writer.save(baseline, reviewedRename);
    expect(outcome).toMatchObject({ kind: 'review', current: { version: 4, value: { name: 'Renamed elsewhere' } } });
    expect(outlineOf(outcome)?.action).toEqual({ label: 'Review Changes', kind: 'review' });
    expect(server.puts).toHaveLength(1);
  });

  it('mirror first: the same rename, and a multi-field edit, are reviewed before anything is sent', async () => {
    for (const change of [reviewedRename, { fields: ['name', 'enabled'], apply: (value: Camera) => ({ ...value, name: 'Mine', enabled: false }) }]) {
      const server = new FakeServer();
      const writer = writerFor(server);
      const baseline = writer.begin();
      server.elsewhere(renamed);
      writer.observe(clone(server.item));
      const outcome = await writer.save(baseline, change);
      expect(outcome).toMatchObject({ kind: 'review', current: { version: 4 } });
      expect(outlineOf(outcome)?.action).toEqual({ label: 'Review Changes', kind: 'review' });
      expect(server.puts).toHaveLength(0);
    }
  });
});

describe('secrets don’t outlive their sheet', () => {
  type Receiver = { name: string; secret_set: boolean; secret?: string };
  const SECRET = 'hunter2-typed-once';
  const receiverFields = (value: Receiver, key: string) => (value as Record<string, unknown>)[key];
  const setReceiver = (value: Receiver, key: string, field: unknown): Receiver => ({ ...value, [key]: field });

  function receiver(options: { secrets?: readonly string[] } = {}) {
    const server = { item: { version: 1, value: { name: 'Pager', secret_set: false } } as Item<Receiver>, puts: 0 };
    const adapter = {
      read: async () => ok(clone(server.item)),
      write: async (value: Receiver, version: number) => {
        server.puts++;
        if (version !== server.item.version) return fail<Item<Receiver>>(412, { ...conflictBody, current_version: server.item.version });
        // The server keeps the secret and never returns it.
        const { secret, ...rest } = value;
        server.item = { version: version + 1, value: { ...rest, secret_set: rest.secret_set || secret !== undefined } };
        return ok(clone(server.item));
      },
      fields: receiverFields,
      hide: (value: Receiver, keys: readonly string[]) => Object.fromEntries(Object.entries(value).filter(([key]) => !keys.includes(key))) as Receiver,
      secrets: options.secrets,
    };
    const context: EngineContext = { connected: () => true };
    const writer = new ItemWriter<Receiver>(adapter, context, clone(server.item));
    return { server, adapter, context, writer };
  }

  /** Every value reachable from `root` through own properties, arrays, maps, sets and weak references, leaving out `skip`. */
  function reachable(root: object, skip: readonly unknown[]): unknown[] {
    const seen = new Set<unknown>();
    const stack: unknown[] = [root];
    while (stack.length) {
      const value = stack.pop();
      if (value === null || value === undefined || seen.has(value) || skip.includes(value)) continue;
      seen.add(value);
      if (typeof value !== 'object' && typeof value !== 'function') continue;
      if (value instanceof WeakRef) stack.push(value.deref());
      if (value instanceof Map) for (const [key, each] of value) stack.push(key, each);
      if (value instanceof Set) for (const each of value) stack.push(each);
      for (const key of Reflect.ownKeys(value)) stack.push((value as Record<PropertyKey, unknown>)[key]);
    }
    return [...seen];
  }

  it('after a secret replacement settles, the writer holds no secret text and not the change', async () => {
    const { adapter, context, writer } = receiver();
    const draft = new FormDraft<Receiver>(writer.begin(), ['name', 'secret'], receiverFields, setReceiver, ['secret']);
    draft.edit('secret', SECRET);
    const change = draft.change();
    expect((await writer.save(draft.baseline, change)).kind).toBe('saved');
    const held = reachable(writer, [adapter, context]);
    expect(held.filter((value) => typeof value === 'string' && value.includes(SECRET))).toEqual([]);
    expect(held.includes(change)).toBe(false);
    expect(held.includes(change.apply)).toBe(false);
    expect(change.replaces).toEqual(['secret']);
  });

  it('a review outcome names the replaced write-only field and never carries its value', async () => {
    const { server, writer } = receiver();
    const draft = new FormDraft<Receiver>(writer.begin(), ['name', 'secret'], receiverFields, setReceiver, ['secret']);
    draft.edit('secret', SECRET);
    server.item = { version: 2, value: { ...server.item.value, name: 'Renamed elsewhere' } };
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome).toMatchObject({ kind: 'review', replaced: ['secret'] });
    expect(JSON.stringify(outcome)).not.toContain(SECRET);
  });

  it('with the adapter naming its write-only fields, a change that doesn’t say it replaces one keeps no secret in its review, its conflict or the history', async () => {
    // A receiver's own change, built by hand: it sets the secret without naming it in `replaces`.
    const plain: Change<Receiver> = { fields: ['name', 'secret'], apply: (value) => ({ ...value, name: 'Pager 2', secret: SECRET }) };
    const one = receiver({ secrets: ['secret'] });
    one.server.item = { version: 2, value: { ...one.server.item.value, name: 'Renamed elsewhere' } };
    const review = await one.writer.save(one.writer.begin(), plain);
    expect(review).toMatchObject({ kind: 'review', replaced: ['secret'] });
    expect(JSON.stringify(review)).not.toContain(SECRET);

    // A 412 whose read fails: a conflict with no current item, and still no secret.
    const two = receiver({ secrets: ['secret'] });
    const baseline = two.writer.begin();
    two.adapter.read = async () => dropped();
    two.server.item = { version: 2, value: two.server.item.value };
    const secretOnly: Change<Receiver> = { fields: ['secret'], apply: (value) => ({ ...value, secret: SECRET }) };
    const conflict = await two.writer.save(baseline, secretOnly);
    expect(conflict.kind === 'conflict' || conflict.kind === 'review').toBe(true);
    expect(JSON.stringify(conflict)).not.toContain(SECRET);

    // Saved: nothing of it in the history, even if the server's answer had carried it back.
    const three = receiver({ secrets: ['secret'] });
    const write = three.adapter.write;
    three.adapter.write = async (value, version) => {
      const answer = await write(value, version);
      return answer.ok ? ok({ ...answer.value, value: { ...answer.value.value, secret: value.secret } }) : answer;
    };
    expect((await three.writer.save(three.writer.begin(), plain)).kind).toBe('saved');
    const held = reachable(three.writer, [three.adapter, three.context, three.writer.item]);
    expect(held.filter((value) => typeof value === 'string' && value.includes(SECRET))).toEqual([]);
  });

  it('a form drops what was typed into a write-only field when its sheet closes', () => {
    const draft = new FormDraft<Receiver>({ version: 1, value: { name: 'Pager', secret_set: false } }, ['name', 'secret'], receiverFields, setReceiver, ['secret']);
    draft.edit('name', 'Pager 2');
    draft.edit('secret', SECRET);
    draft.close();
    expect(JSON.stringify(draft.draft)).not.toContain(SECRET);
    expect(draft.draft.name).toBe('Pager 2');
  });
});

describe('reconciliation reads are guarded and ordered', () => {
  const listening = () => {
    const socket = { back: null as (() => void) | null };
    return { socket, reconnected: (run: () => void) => { socket.back = run; return () => { socket.back = null; }; } };
  };

  it('the socket coming back while the first read is out, then that read failing: read again, and settled', async () => {
    const server = new FakeServer();
    const { socket, reconnected } = listening();
    const writer = writerFor(server, { reconnected });
    server.next = () => dropped();
    let reads = 0;
    let releaseRead!: () => void;
    const read = server.read;
    server.read = async () => {
      if (++reads > 1) return read();
      await new Promise<void>((done) => { releaseRead = done; });
      return dropped();
    };
    const steps: string[] = [];
    const outcome = writer.save(writer.begin(), keepChange(14), (step) => steps.push(step.kind));
    await vi.waitFor(() => expect(reads).toBe(1));
    socket.back?.();
    releaseRead();
    expect(await outcome).toEqual({ kind: 'unclear', observed: null });
    await vi.waitFor(() => expect(writer.unsettled).toBe(false));
    expect(steps).toEqual(['unclear', 'read']);
    expect(reads).toBe(2);
  });

  it('readAgain after the lifetime ended sends nothing', async () => {
    const server = new FakeServer();
    const life = new Lifetime();
    const writer = writerFor(server, { lifetime: () => life });
    let reads = 0;
    server.read = async () => { reads++; return ok(clone(server.item)); };
    life.end();
    expect(await writer.readAgain()).toBeNull();
    expect(reads).toBe(0);
  });

  it('a held reconciliation reply older than a later save is never shown', async () => {
    const server = new FakeServer();
    const { socket, reconnected } = listening();
    const writer = writerFor(server, { reconnected });
    server.next = () => dropped();
    let readsFail = true;
    let releaseRead!: () => void;
    const held = new Promise<void>((done) => { releaseRead = done; });
    server.read = async () => {
      if (readsFail) return dropped();
      const snapshot = clone(server.item);
      await held;
      return ok(snapshot);
    };
    const steps: string[] = [];
    const say = (step: Progress<Camera>) => steps.push(step.kind === 'read' ? `read ${step.observed === 'gone' ? 'gone' : `v${step.observed.version}`}` : step.kind);
    expect((await writer.save(writer.begin(), keepChange(14), say)).kind).toBe('unclear');
    readsFail = false;
    socket.back?.();
    expect(await writer.save(writer.begin(), keepChange(21))).toMatchObject({ kind: 'saved', item: { version: 4 } });
    releaseRead();
    await new Promise((done) => setTimeout(done, 0));
    expect(steps).toEqual(['unclear']);
    expect(writer.item?.version).toBe(4);
    expect(writer.unsettled).toBe(false);
  });
});

describe('provenance lasts as long as an open edit needs it', () => {
  it('an open rename keeps the provenance of its normalized value through 32 unrelated saves', async () => {
    const server = new FakeServer();
    const writer = writerFor(server);
    const release = holdAnswer(server);
    const first = writer.save(writer.begin(), nameChange('  Gate east  '));
    await sent(server, 1);
    const open = writer.begin();
    release();
    expect(await first).toMatchObject({ kind: 'saved', item: { value: { name: 'Gate east' } } });
    for (let i = 0; i < 32; i++) expect((await writer.save(writer.begin(), keepChange(10 + (i % 5)))).kind).toBe('saved');
    expect((await writer.save(open, nameChange('Gate west'))).kind).toBe('saved');
    expect(server.item.value.name).toBe('Gate west');
  });

  it('a no-op that returned v3 doesn’t hide this writer’s later v3→v4 write from a form begun at v3', async () => {
    const server = new FakeServer();
    const write = server.write;
    server.write = async (value, version) => {
      if (version === server.item.version && sameValue(value, server.item.value)) {
        server.puts.push({ version, value: clone(value) });
        return ok(clone(server.item));
      }
      return write(value, version);
    };
    const writer = writerFor(server);
    const form = writer.begin();
    expect(await writer.save(writer.begin(), nameChange(server.item.value.name))).toMatchObject({ kind: 'saved', item: { version: 3 } });
    expect(await writer.save(writer.begin(), keepChange(14))).toMatchObject({ kind: 'saved', item: { version: 4 } });
    const outcome = await writer.save(form, { fields: ['name'], review: true, apply: (value) => ({ ...value, name: 'From the form' }) });
    expect(outcome).toMatchObject({ kind: 'saved', item: { version: 5 } });
  });
});

function outlineOf(outcome: Outcome<Camera>) {
  return outcomeLine(outcome, { say: daysOf, shown: cameraPut as Camera });
}

describe('an answer carrying Retry-After is never sent again automatically', () => {
  const context = { connected: () => true };
  const withRetry = <T>(status: number, seconds: number): Result<T> =>
    ({ ok: false, kind: 'api', code: 'unavailable' as never, error: { code: 'unavailable', message: 'Busy.' }, status, retryAfter: seconds });

  it('a first send answered 502 with Retry-After stops: unresolved with its invocation and the wait, no second send', async () => {
    const keys: string[] = [];
    const outcome = await action(context, async (key) => { keys.push(key); return withRetry(502, 7); });
    expect(keys).toHaveLength(1);
    expect(outcome).toEqual({ kind: 'unclear', observed: null, invocation: expect.any(Invocation), retryAfterMs: 7000 });
  });

  it('Check Again (a resumed invocation) answered 502 with Retry-After sends once, and hands the wait back', async () => {
    const keys: string[] = [];
    const first = await action(context, async (key) => { keys.push(key); return dropped(); });
    const resume = first.kind === 'unclear' ? first.invocation : undefined;
    expect(keys).toHaveLength(2);
    const again = await action(context, async (key) => { keys.push(key); return withRetry(502, 30); }, { resume });
    expect(keys).toHaveLength(3);
    expect(again).toEqual({ kind: 'unclear', observed: null, invocation: resume, retryAfterMs: 30_000 });
  });

  it('a replay told to try later carries its Retry-After', async () => {
    let calls = 0;
    const outcome = await action(context, async () => (++calls === 1 ? dropped() : withRetry(429, 12)));
    expect(calls).toBe(2);
    expect(outcome).toEqual({ kind: 'unclear', observed: null, invocation: expect.any(Invocation), retryAfterMs: 12_000 });
  });
});

describe('an answer the caller can’t settle leaves the invocation unresolved', () => {
  const context = { connected: () => true };
  const bareConflict = (failure: Exclude<Result<unknown>, { ok: true }>) =>
    failure.kind === 'api' && failure.status === 409 && failure.error.code === 'conflict';

  it('a bare 409 conflict on a replay, with `unresolved` for it, is unclear with the invocation, not pending or refused', async () => {
    let calls = 0;
    const outcome = await action(context, async () => (++calls === 1 ? dropped() : fail(409, { code: 'conflict', message: 'Busy.' })),
      { unresolved: bareConflict });
    expect(calls).toBe(2);
    expect(outcome).toEqual({ kind: 'unclear', observed: null, invocation: expect.any(Invocation) });
  });

  it('`already_issued` and `idempotency_mismatch` still settle as before', async () => {
    let calls = 0;
    expect(await issue(context, async () => (++calls === 1 ? dropped() : fail(409, { code: 'already_issued', message: 'Issued.' })),
      { unresolved: bareConflict })).toEqual({ kind: 'already-issued' });
    calls = 0;
    expect(await issue(context, async () => (++calls === 1 ? dropped() : fail(409, { code: 'idempotency_mismatch', message: 'Changed.' })),
      { unresolved: bareConflict })).toMatchObject({ kind: 'refused', code: 'idempotency_mismatch' });
  });
});
