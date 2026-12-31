// Settings → Notifications without a browser: the schedule split
// and join, each custom part kept exactly on save, a rule round trip, a 412 on Replace Receiver that shows the review
// and sends nothing, and a failing channel's dot; with the API's fixtures for rules, channels and deliveries.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';
import channelFixture from '../../crates/sw-api/fixtures/notification-channel.json';
import deliveriesFixture from '../../crates/sw-api/fixtures/notification-deliveries.json';
import ruleFixture from '../../crates/sw-api/fixtures/notification-rule.json';
import conflictBody from '../../crates/sw-api/fixtures/conflict.json';
import type { ApiError, ChannelType, NotificationChannel, NotificationDelivery, NotificationRule, PutNotificationChannel, WeeklyInterval } from '../src/lib/sw/api';
import type { Control, Result } from '../src/lib/sw/control';
import { FormDraft, ItemWriter, Lifetime, type EngineContext, type Item } from '../src/ui/settings/engine';
import { CHANNEL_LIMIT, deliveriesFor, DELIVERIES_ALL, DELIVERIES_POLL_MS, notificationsAttentionFor, RECENT_LIMIT, type Deliveries } from '../src/ui/settings/notification-data';
import {
  channelAdapter, enabledChange, receiverWriter, ruleAdapter, renameChange, ruleField, RULE_FIELDS,
} from '../src/ui/settings/notification-writes';
import {
  atOf, channelKinds, channelLine, channelStatus, clearedWords, DAYS, daysWords, deliveryState, emptyReceiver, eventsOf,
  eventsWords, failureWords, joinIntervals, kindWords, newRule, notificationsAttention, receiverDetails, receiverProblem, receiverSettings, ruleLine,
  ruleReviewRows, scheduleOf, scheduleWords, sendsEnd, splitTimes, TEST_KEY_MS, testKeyUsable, withEvents, type Names, type Times,
} from '../src/ui/settings/notifications';
import { canKeepEmailCredential, editEmail, emailDetails } from '../src/ui/settings/email-receiver';
import { editMqtt, withTls } from '../src/ui/settings/mqtt-receiver';
import { pathField } from '../src/ui/settings/fields';
import { WriteSession } from '../src/ui/settings/write-session';
import type { SessionStore } from '../src/ui/session';

const ok = <T>(value: T, status = 200): Result<T> => ({ ok: true, value, headers: new Headers(), status });
const fail = <T>(status: number, error: ApiError): Result<T> => ({ ok: false, kind: 'api', code: error.code as never, error, status });
const clone = <T>(value: T): T => structuredClone(value);
const BOISE = 'America/Boise';
const rule = () => clone(ruleFixture.value) as NotificationRule;
const iv = (day: WeeklyInterval['day'], start: number, end: number): WeeklyInterval => ({ day, start_minute: start, end_minute: end });

const context: EngineContext = { connected: () => true };

it('edits saved Resend settings with an empty key and requires a key for another method', () => {
  const saved = {
    method: 'resend', from: 'sender@example.invalid', to: 'owner@example.invalid', credential_set: true,
  } as const;
  const draft = { ...emptyReceiver('email'), email: editEmail(saved) };
  expect(draft.email).toMatchObject({ mode: 'service', service: 'resend', from: saved.from, to: saved.to, apiKey: '' });
  draft.email.from = 'updated@example.invalid';
  expect(receiverProblem(draft, { email: saved })).toBeNull();
  expect(receiverSettings(draft)).toEqual({ email: { method: 'resend', from: draft.email.from, to: saved.to } });
  draft.email.service = 'postmark';
  expect(receiverProblem(draft, { email: saved })).toMatch(/Enter the API key/);
});

const savedSmtp = {
  method: 'smtp', host: '127.0.0.1', port: 465, security: 'tls', account: 'sender@example.invalid', credential_set: true,
} as const;

it('requires the SMTP password again after changing the host, port, or account', () => {
  const saved = { ...savedSmtp, to: 'owner@example.invalid' };
  const opening = editEmail(saved);
  expect(canKeepEmailCredential(opening, saved)).toBe(true);
  for (const change of [{ host: '127.0.0.2' }, { port: 587 }, { account: 'other@example.invalid' }, { provider: 'gmail' as const }]) {
    const draft = { ...emptyReceiver('email'), email: { ...opening, ...change } };
    expect(canKeepEmailCredential(draft.email, saved)).toBe(false);
    expect(receiverProblem(draft, { email: saved })).toMatch(/app password/);
    draft.email.password = 'fixture-password';
    expect(receiverProblem(draft, { email: saved })).toBeNull();
  }
});

it('keeps the default SMTP recipient blank in the form and omitted on save', () => {
  const draft = { ...emptyReceiver('email'), email: editEmail(savedSmtp) };
  expect(draft.email.smtpTo).toBe('');
  expect(emailDetails(savedSmtp)).toContainEqual(['To', savedSmtp.account]);
  draft.email.account = 'other@example.invalid';
  expect(receiverSettings(draft).email).not.toHaveProperty('to');
});

describe('the schedule split and join', () => {
  it('stores a time past midnight as two intervals, one each day, and Sunday runs into Monday', () => {
    expect(splitTimes({ days: ['mon'], start: 22 * 60, end: 6 * 60 })).toEqual([iv('mon', 1320, 1440), iv('tue', 0, 360)]);
    expect(splitTimes({ days: ['sun'], start: 23 * 60, end: 60 })).toEqual([iv('mon', 0, 60), iv('sun', 1380, 1440)]);
    expect(splitTimes({ days: ['sat', 'sun'], start: 9 * 60, end: 17 * 60 })).toEqual([iv('sat', 540, 1020), iv('sun', 540, 1020)]);
    // Until midnight is one interval; the same from and to is the whole 24 hours from it.
    expect(splitTimes({ days: ['wed'], start: 20 * 60, end: 0 })).toEqual([iv('wed', 1200, 1440)]);
    expect(splitTimes({ days: ['wed'], start: 0, end: 0 })).toEqual([iv('wed', 0, 1440)]);
    expect(splitTimes({ days: ['wed'], start: 600, end: 600 })).toEqual([iv('wed', 600, 1440), iv('thu', 0, 600)]);
  });

  it('joins the intervals back into the same days and times, for every from, to and set of days', () => {
    const daySets: Times['days'][] = [[...DAYS], ['mon', 'tue', 'wed', 'thu', 'fri'], ['sat', 'sun'], ['sun'], ['mon', 'wed', 'fri']];
    let checked = 0;
    for (const days of daySets) {
      for (let start = 0; start < 1440; start += 90) {
        for (let end = 0; end < 1440; end += 75) {
          const times = { days, start, end };
          const joined = joinIntervals(splitTimes(times));
          expect(joined, JSON.stringify(times)).not.toBeNull();
          // The same intervals again: what the sheet shows is what is stored.
          expect(splitTimes(joined!)).toEqual(splitTimes(times));
          checked++;
        }
      }
    }
    expect(checked).toBeGreaterThan(1000);
  });

  it('shows a pair across midnight as one only when it is exactly that pair', () => {
    expect(joinIntervals([iv('mon', 1320, 1440), iv('tue', 0, 360)])).toEqual({ days: ['mon'], start: 1320, end: 360 });
    // The fixture: two intervals on Monday, the morning one not the continuation of a Sunday evening: custom.
    expect(joinIntervals(ruleFixture.value.schedule.intervals as WeeklyInterval[])).toBeNull();
    // Different times on different days, and a pair whose second half is missing on one day: custom.
    expect(joinIntervals([iv('mon', 540, 1020), iv('tue', 600, 1020)])).toBeNull();
    expect(joinIntervals([iv('mon', 1320, 1440), iv('tue', 0, 360), iv('tue', 1320, 1440)])).toBeNull();
    expect(joinIntervals([])).toBeNull();
  });

  it('is custom in a time zone other than the server’s, and any time without a schedule', () => {
    const schedule = { zone: BOISE, intervals: splitTimes({ days: [...DAYS], start: 1320, end: 360 }) };
    expect(atOf(schedule, BOISE)).toEqual({ kind: 'times', days: [...DAYS], start: 1320, end: 360 });
    expect(atOf({ ...schedule, zone: 'Europe/London' }, BOISE)).toEqual({ kind: 'custom' });
    expect(atOf(null, BOISE)).toEqual({ kind: 'any' });
    expect(scheduleOf({ kind: 'any' }, BOISE)).toBeNull();
  });

  it('names the days', () => {
    expect(daysWords([...DAYS])).toBe('');
    expect(daysWords(['mon', 'tue', 'wed', 'thu', 'fri'])).toBe('Mon–Fri');
    expect(daysWords(['sat', 'sun'])).toBe('Sat, Sun');
    expect(daysWords(['mon', 'wed', 'fri'])).toBe('Mon, Wed, Fri');
  });
});

describe('the Events choice', () => {
  it('reads people, vehicles or animals, plain motion and any event, and what it can’t express as custom', () => {
    expect(eventsOf({ kinds: [], classes: [] })).toEqual({ kind: 'objects', classes: [] });
    expect(eventsOf({ kinds: ['object'], classes: [1, 2] })).toEqual({ kind: 'objects', classes: [1, 2] });
    expect(eventsOf({ kinds: ['motion'], classes: [] })).toEqual({ kind: 'motion' });
    expect(eventsOf({ kinds: ['object', 'motion'], classes: [] })).toEqual({ kind: 'any' });
    // Species, both kinds with classes, motion with classes: custom.
    expect(eventsOf({ kinds: ['object'], classes: [301] })).toEqual({ kind: 'custom' });
    expect(eventsOf({ kinds: ['object', 'motion'], classes: [1] })).toEqual({ kind: 'custom' });
    expect(eventsOf({ kinds: ['motion'], classes: [1] })).toEqual({ kind: 'custom' });
  });

  it('keeps the rule’s own way of saying object only when the choice stays people, vehicles or animals', () => {
    const none = { kinds: [] as string[], classes: [] as number[] };
    expect(withEvents(none, { kind: 'objects', classes: [3, 1] })).toEqual({ kinds: [], classes: [1, 3] });
    expect(withEvents({ kinds: ['object'], classes: [] }, { kind: 'objects', classes: [] })).toEqual({ kinds: ['object'], classes: [] });
    expect(withEvents(none, { kind: 'any' })).toEqual({ kinds: ['object', 'motion'], classes: [] });
    expect(withEvents({ kinds: ['motion'], classes: [] }, { kind: 'objects', classes: [2] })).toEqual({ kinds: ['object'], classes: [2] });
  });
});

const names = (overrides: Partial<Names> = {}): Names => ({
  camera: (id) => ({ '00000000-0000-4000-8000-000000000002': 'Front porch', cam2: 'Side gate' } as Record<string, string>)[id] ?? null,
  zone: (id) => (id === '00000000-0000-4000-8000-000000000010' ? 'Gate' : null),
  channel: (id) => (id === channelFixture.id ? 'Phones' : null),
  className: (code) => ({ 301: 'Bear', 302: 'mountain lion' } as Record<number, string>)[code] ?? `class ${code}`,
  serverZone: BOISE,
  ...overrides,
});

describe('a rule’s line', () => {
  it('says what the rule really matches', () => {
    const value: NotificationRule = { ...rule(), schedule: { zone: BOISE, intervals: splitTimes({ days: [...DAYS], start: 1320, end: 360 }) }, cooldown_us: 0 };
    expect(ruleLine(value, names())).toBe('People · Front porch · Gate zone · also when home · 22:00 – 06:00 · to Phones');
    expect(ruleLine({ ...value, cameras: [], zones: [], classes: [301, 302], schedule: null, cooldown_us: 300_000_000 }, names()))
      .toBe('Bear, mountain lion · every camera · also when home · to Phones, at most once every 5 minutes');
    expect(ruleLine({ ...value, schedule: { ...value.schedule!, zone: 'Europe/London' }, cooldown_us: 420_000_000, channel_ids: ['gone'] }, names()))
      .toBe('People · Front porch · Gate zone · also when home · custom times, set through the API (Europe/London) · to a deleted place, at most once every 7 minutes');
    expect(ruleLine({ ...value, cameras: ['00000000-0000-4000-8000-000000000002', 'removed'] }, names())).toContain('Front porch, a removed camera');
    expect(ruleLine({ ...value, left_objects: true }, names())).toBe('People, left and removed objects · Front porch · Gate zone · also when home · 22:00 – 06:00 · to Phones');
  });

  it('says also when home for a rule that is, is for Away when it is new, and reviews the switch as on or off', () => {
    expect(newRule(channelFixture.id).modes).toEqual(['away']);
    const always: NotificationRule = { ...rule(), schedule: null, cooldown_us: 0 };
    const away: NotificationRule = { ...always, modes: ['away'] };
    expect(ruleLine(away, names())).toBe('People · Front porch · Gate zone · to Phones');
    expect(ruleLine(always, names())).toBe('People · Front porch · Gate zone · also when home · to Phones');
    expect(ruleLine({ ...always, modes: ['home'] }, names())).toBe('People · Front porch · Gate zone · only when home · to Phones');
    const timed = { ...away, schedule: { zone: BOISE, intervals: splitTimes({ days: ['mon', 'tue', 'wed', 'thu', 'fri'], start: 480, end: 1080 }) } };
    expect(ruleLine(timed, names())).toBe('People · Front porch · Gate zone · Mon–Fri 08:00 – 18:00 · to Phones');
    expect(ruleReviewRows(['modes'], away, { ...away, modes: [] }, names())).toEqual([{ key: 'modes', title: 'Also when home', keys: ['modes'], theirs: 'off', yours: 'on' }]);
    // The server leaves out what is always, so a rule saved with an empty list is the rule that was asked for.
    expect(ruleField(always, 'modes')).toEqual(ruleField({ ...always, modes: [] }, 'modes'));
  });

  it('lists all places in rule summaries and change reviews', () => {
    const named = names({ channel: (id) => ({ email: 'Email', phone: 'Pushover' } as Record<string, string>)[id] ?? null });
    const theirs = { ...rule(), channel_ids: ['email', 'phone'] };
    const yours = { ...theirs, channel_ids: ['email'] };
    expect(ruleLine(theirs, named)).toContain('to Email, Pushover');
    expect(RULE_FIELDS).toContain('channel_ids');
    expect(ruleField(theirs, 'channel_ids')).toEqual(['email', 'phone']);
    expect(ruleReviewRows(['channel_ids'], theirs, yours, named)).toEqual([
      { key: 'channel_ids', title: 'To', keys: ['channel_ids', 'apple_devices', 'send_end'], theirs: 'Email, Pushover', yours: 'Email' },
    ]);
  });

  it('reviews Apple accounts, end alerts, and channels as one recipient choice', () => {
    const named = names({ channel: () => 'Email', account: () => 'Household' });
    const theirs = { ...rule(), channel_ids: ['email'] };
    const yours = { ...theirs, channel_ids: [], apple_devices: { account_ids: ['household'], send_end: true } };
    expect(ruleLine(yours, named)).toContain('to Apple devices for Household, at the start and end');
    expect(ruleReviewRows(['apple_devices'], theirs, yours, named)).toEqual([
      { key: 'channel_ids', title: 'To', keys: ['channel_ids', 'apple_devices', 'send_end'], theirs: 'Email', yours: 'Apple devices for Household, at the start and end' },
    ]);
    // Said once for the whole rule, unless the two were set apart through the API.
    const both = { ...theirs, send_end: true, apple_devices: { account_ids: ['household'], send_end: true } };
    expect(ruleLine({ ...both, cooldown_us: 300_000_000 }, named)).toContain('to Email, Apple devices for Household, at the start and end, at most once every 5 minutes');
    expect(ruleReviewRows(['send_end'], { ...both, send_end: false }, both, named))
      .toMatchObject([{ theirs: 'Email, Apple devices for Household (start and end)', yours: 'Email, Apple devices for Household, at the start and end' }]);
    expect(ruleReviewRows(['send_end'], theirs, { ...theirs, send_end: true }, named)).toMatchObject([{ theirs: 'Email', yours: 'Email, at the start and end' }]);
  });

  it('has one end switch for the channels and the Apple devices', () => {
    const apple = (account_ids: string[], send_end: boolean) => ({ account_ids, send_end });
    expect(newRule(channelFixture.id).send_end).toBe(false);
    expect(RULE_FIELDS).toContain('send_end');
    expect(ruleField({ ...rule(), send_end: undefined }, 'send_end')).toBe(false);
    // On when either is on; without accounts the Apple one says nothing.
    expect(sendsEnd({ ...rule(), send_end: undefined })).toBe(false);
    expect(sendsEnd({ ...rule(), send_end: true, apple_devices: apple(['a'], false) })).toBe(true);
    expect(sendsEnd({ ...rule(), send_end: false, apple_devices: apple(['a'], true) })).toBe(true);
    expect(sendsEnd({ ...rule(), send_end: false, apple_devices: apple([], true) })).toBe(false);
  });

  it('handles left_objects in newRule, RULE_FIELDS, ruleField, review rows, and preserves it on unrelated edits', () => {
    expect(RULE_FIELDS).toContain('left_objects');
    expect(newRule(channelFixture.id).left_objects).toBe(false);
    expect(ruleField({ ...rule(), left_objects: undefined }, 'left_objects')).toBe(false);
    expect(ruleField({ ...rule(), left_objects: true }, 'left_objects')).toBe(true);
    expect(ruleField(rule(), 'name')).toBe(rule().name);

    const [row] = ruleReviewRows(['left_objects'], { ...rule(), left_objects: true }, { ...rule(), left_objects: false }, names());
    expect(row).toEqual({ key: 'left_objects', title: 'Left and removed objects', keys: ['left_objects'], theirs: 'on', yours: 'off' });

    const server = new RuleServer();
    server.item = { ...server.item, value: { ...rule(), left_objects: true } };
    const writer = new ItemWriter(server.adapter, context, clone(server.item));
    const draft = new FormDraft<NotificationRule>(writer.begin(), RULE_FIELDS, ruleField, (value, key, field) => ({ ...value, [key]: field }));
    draft.edit('name', 'Renamed');
    expect(draft.draft.left_objects).toBe(true);
  });
});

/** A rule on a fake server: GET, PUT with If-Match (412 with the fixture's body when stale), DELETE. */
class RuleServer {
  item: Item<NotificationRule> = { version: ruleFixture.version, value: rule() };
  readonly puts: { version: number; value: NotificationRule }[] = [];
  readonly adapter = {
    read: async (): Promise<Result<Item<NotificationRule>>> => ok(clone(this.item)),
    write: async (value: NotificationRule, version: number): Promise<Result<Item<NotificationRule>>> => {
      this.puts.push({ version, value: clone(value) });
      if (version !== this.item.version) return fail(412, { ...(conflictBody as ApiError), current_version: this.item.version });
      this.item = { version: version + 1, value: clone(value) };
      return ok(clone(this.item));
    },
    fields: (value: NotificationRule, key: string) => pathField(value, key),
  };
}

const ruleDraft = (writer: ItemWriter<NotificationRule>) =>
  new FormDraft<NotificationRule>(writer.begin(), RULE_FIELDS, (value, key) => pathField(value, key), (value, key, field) => ({ ...value, [key]: field }));

describe('the rule sheet saves', () => {
  it('keeps each custom part exactly when the rest of the rule is saved', async () => {
    const server = new RuleServer();
    // Species, a time zone other than the server's, two intervals on one day and a cooldown not in the list.
    server.item = { ...server.item, value: { ...rule(), classes: [301, 1], kinds: ['object', 'motion'], schedule: { zone: 'Europe/London', intervals: [iv('mon', 1260, 1440), iv('mon', 0, 360)] }, cooldown_us: 420_000_000 } };
    const before = clone(server.item.value);
    const writer = new ItemWriter(server.adapter, context, clone(server.item));
    const draft = ruleDraft(writer);
    draft.edit('name', 'Bears at night');
    draft.edit('cameras', []);
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('saved');
    expect(server.puts).toHaveLength(1);
    expect(server.puts[0].value).toEqual({ ...before, name: 'Bears at night', cameras: [] });
    // Untouched, the intervals keep their order and the custom parts their values, byte for byte.
    expect(JSON.stringify(server.puts[0].value.schedule)).toBe(JSON.stringify(before.schedule));
  });

  it('writes back what it read when nothing is changed, and a new rule reads back as the sheet chose it', async () => {
    const server = new RuleServer();
    const writer = new ItemWriter(server.adapter, context, clone(server.item));
    const draft = ruleDraft(writer);
    expect(draft.dirty).toBe(false);
    // A new rule from the sheet's choices: People and Animals on two cameras, Mon–Fri 22:00 – 06:00, every 15 minutes.
    let value = withEvents(newRule(channelFixture.id), { kind: 'objects', classes: [1, 3] });
    value = { ...value, name: 'Night', cameras: ['a', 'b'], schedule: scheduleOf({ kind: 'times', days: ['mon', 'tue', 'wed', 'thu', 'fri'], start: 1320, end: 360 }, BOISE), cooldown_us: 900_000_000 };
    const stored = JSON.parse(JSON.stringify(value)) as NotificationRule;
    expect(eventsOf(stored)).toEqual({ kind: 'objects', classes: [1, 3] });
    expect(atOf(stored.schedule, BOISE)).toEqual({ kind: 'times', days: ['mon', 'tue', 'wed', 'thu', 'fri'], start: 1320, end: 360 });
    expect(stored.schedule?.intervals).toHaveLength(10);
  });

  it('reviews a sheet save after another device changed the rule, and sends nothing', async () => {
    const server = new RuleServer();
    const writer = new ItemWriter(server.adapter, context, clone(server.item));
    const draft = ruleDraft(writer);
    draft.edit('name', 'Mine');
    // Another device turns the rule's cooldown to an hour.
    server.item = { version: server.item.version + 1, value: { ...server.item.value, cooldown_us: 3_600_000_000 } };
    const outcome = await writer.save(draft.baseline, draft.change());
    expect(outcome.kind).toBe('review');
    expect(server.puts).toHaveLength(1);
    if (outcome.kind !== 'review') return;
    expect(draft.review(outcome.current).map((row) => row.key)).toEqual(['cooldown_us']);
    draft.resolve(outcome.current, { cooldown_us: 'theirs' });
    expect(await writer.save(draft.baseline, draft.change())).toMatchObject({ kind: 'saved' });
    expect(server.item.value).toMatchObject({ name: 'Mine', cooldown_us: 3_600_000_000 });
  });

  it('sends the switch once more when only other fields changed', async () => {
    const server = new RuleServer();
    const writer = new ItemWriter(server.adapter, context, clone(server.item));
    const baseline = writer.begin();
    server.item = { version: server.item.version + 1, value: { ...server.item.value, name: 'Renamed elsewhere' } };
    expect(await writer.save(baseline, enabledChange(false))).toMatchObject({ kind: 'saved' });
    expect(server.puts.map((put) => put.version)).toEqual([2, 3]);
    expect(server.item.value).toMatchObject({ name: 'Renamed elsewhere', enabled: false });
  });
});

/** A channel on a fake server, as the control client sees it: what each PUT received, and 412 when stale. */
class ChannelServer {
  item: Item<NotificationChannel> = { version: 1, value: clone(channelFixture.value) as NotificationChannel };
  readonly bodies: { version: number; body: PutNotificationChannel }[] = [];
  /** The next PUT is lost on its way: the server never sees it and the client gets no answer. */
  drop = false;
  readonly client = {
    notificationChannel: async (): Promise<Result<Item<NotificationChannel>>> => ok(clone(this.item)),
    putNotificationChannel: async (_id: string, body: PutNotificationChannel, condition: { match?: string }): Promise<Result<Item<NotificationChannel>>> => {
      if (this.drop) {
        this.drop = false;
        return { ok: false, kind: 'network', message: 'dropped' };
      }
      const version = Number(condition.match?.replaceAll('"', ''));
      this.bodies.push({ version, body: clone(body) });
      if (version !== this.item.version) return fail(412, { ...(conflictBody as ApiError), current_version: this.item.version });
      this.item = { version: version + 1, value: { ...this.item.value, name: body.name, type: body.type } };
      return ok(clone(this.item));
    },
    deleteNotificationChannel: async (): Promise<Result<unknown>> => ok(null),
  } as unknown as Control;
}

describe('a channel', () => {
  it('passes the engine’s abort signal to every notification GET, so a reconciliation read ends with its owner', async () => {
    const signals: (AbortSignal | undefined)[] = [];
    const answer = (_id: string, signal?: AbortSignal) => { signals.push(signal); return Promise.resolve(ok({ version: 1, value: {} })); };
    const client = { notificationRule: answer, notificationChannel: answer } as unknown as Control;
    const stop = new AbortController();
    await ruleAdapter(client, 'r', () => null).read(stop.signal);
    await channelAdapter(client, 'c', () => null).read(stop.signal);
    expect(signals).toEqual([stop.signal, stop.signal]);
  });

  it('renames without sending the receiver, and replaces the whole receiver when asked', async () => {
    const server = new ChannelServer();
    const writer = new ItemWriter(channelAdapter(server.client, 'c', () => null), context, clone(server.item));
    expect(await writer.save(writer.begin(), renameChange('  Phone  '))).toMatchObject({ kind: 'saved' });
    expect(server.bodies[0].body).toEqual({ name: 'Phone', type: 'ntfy' });
    const settings = receiverSettings({ ...emptyReceiver('ntfy'), server: 'https://ntfy.example.test/', topic: 'porch' });
    const sheet = receiverWriter(server.client, 'c', () => null, context, clone(server.item));
    expect(server.bodies).toHaveLength(1);
    expect(await sheet.replace(sheet.writer.begin(), 'ntfy', settings)).toMatchObject({ kind: 'saved' });
    expect(server.bodies[1].body).toEqual({ name: 'Phone', type: 'ntfy', settings: { server: 'https://ntfy.example.test/', topic: 'porch' } });
  });

  it('sends a submitted receiver after its sheet closes and the preceding delete is refused', async () => {
    const server = new ChannelServer();
    const notices = vi.fn();
    const session = new WriteSession(notices);
    let refuse!: () => void;
    server.client.deleteNotificationChannel = () => new Promise((resolve) => {
      refuse = () => resolve(fail(409, { code: 'conflict', message: 'A rule still uses this channel.' }));
    });
    const engine = { ...context, writeSession: () => session };
    const deleteSheet = new Lifetime();
    const deleting = new ItemWriter(channelAdapter(server.client, 'c', () => server.item),
      { ...engine, lifetime: () => deleteSheet }, server.item);
    const deleted = deleting.remove(deleting.begin());
    deleteSheet.end();

    const replaceSheet = new Lifetime();
    const submitted = receiverSettings({ ...emptyReceiver('ntfy'), server: 'https://ntfy.example.test/', topic: 'porch', token: 'test-token' });
    const replacing = receiverWriter(server.client, 'c', () => server.item, { ...engine, lifetime: () => replaceSheet }, server.item);
    const replaced = replacing.replace(replacing.writer.begin(), 'ntfy', submitted);
    replaceSheet.end();
    refuse();
    await Promise.all([deleted, replaced]);
    expect(server.bodies).toEqual([{ version: 1, body: { name: channelFixture.value.name, type: 'ntfy', settings: submitted } }]);
    expect(notices).toHaveBeenCalledTimes(1); // The refused delete only.
  });

  it('keeps the receiver out of everything the engine holds: its values and each review', async () => {
    const server = new ChannelServer();
    const secret = 'topic-that-must-not-stay';
    const settings = { server: 'https://ntfy.example.test/', topic: secret };
    const sheet = receiverWriter(server.client, 'c', () => null, context, clone(server.item));
    const baseline = sheet.writer.begin();
    server.item = { ...server.item, version: 2 };
    const review = await sheet.replace(baseline, 'ntfy', settings);
    expect(review.kind).toBe('review');
    expect(JSON.stringify(review)).not.toContain(secret);
    expect(JSON.stringify(sheet.writer.shown)).not.toContain(secret);
    // Another device changed the kind: reviewed again (a replaced receiver is never built on a changed channel), and
    // that doesn't hold it either.
    server.item = { version: 3, value: { ...server.item.value, type: 'webhook' } };
    sheet.writer.observe(clone(server.item));
    const again = await sheet.replace(baseline, 'ntfy', settings);
    expect(again).toMatchObject({ kind: 'review', current: { version: 3 } });
    expect(JSON.stringify(again)).not.toContain(secret);
    expect(JSON.stringify(sheet.writer.shown)).not.toContain(secret);
  });

  it('shows the review on a 412 on Replace Receiver and sends nothing again', async () => {
    const server = new ChannelServer();
    const sheet = receiverWriter(server.client, 'c', () => null, context, clone(server.item));
    const settings = { server: 'https://ntfy.example.test/', topic: 'porch' };
    const baseline = sheet.writer.begin();
    // Another device replaced the receiver: the public fields are the same, only the version moved.
    server.item = { ...server.item, version: 2 };
    const outcome = await sheet.replace(baseline, 'ntfy', settings);
    expect(outcome.kind).toBe('review');
    expect(server.bodies).toHaveLength(1);
    expect(server.bodies[0].version).toBe(1);
    // Nothing more goes out by itself.
    await new Promise((done) => setTimeout(done, 20));
    expect(server.bodies).toHaveLength(1);
  });

  it('an unclear Replace Receiver reports the newer version it then finds, for the sheet to review', async () => {
    const server = new ChannelServer();
    const sheet = receiverWriter(server.client, 'c', () => null, context, clone(server.item));
    const settings = { server: 'https://ntfy.example.test/', topic: 'porch' };
    const baseline = sheet.writer.begin();
    server.drop = true;
    // While the PUT is lost, another device commits its own receiver: version 2.
    const sending = sheet.replace(baseline, 'ntfy', settings);
    server.item = { version: 2, value: { ...server.item.value, token_set: false } };
    const outcome = await sending;
    expect(outcome).toMatchObject({ kind: 'unclear', observed: { version: 2 } });
    expect(server.bodies).toHaveLength(0);
  });

  it('asks first without sending when the mirror already shows a version the person didn’t see', async () => {
    const server = new ChannelServer();
    const sheet = receiverWriter(server.client, 'c', () => null, context, clone(server.item));
    const settings = { server: 'https://x.test/', topic: 't' };
    const baseline = sheet.writer.begin();
    server.item = { version: 2, value: { ...server.item.value, name: 'Phones (Sam)' } };
    sheet.writer.observe(clone(server.item));
    expect((await sheet.replace(baseline, 'ntfy', settings)).kind).toBe('review');
    expect(server.bodies).toHaveLength(0);
  });

  it('names its kind, header names and the secrets that are set', () => {
    expect(channelLine(channelFixture.value as NotificationChannel)).toBe('ntfy · token set');
    expect(channelLine({ name: 'HA', type: 'webhook', header_names: ['Authorization'], signing_secret_set: true, token_set: false }))
      .toBe('Webhook · Authorization header · signing secret set');
    expect(channelLine({ name: 'My phone', type: 'pushover', header_names: [], signing_secret_set: false, token_set: false }))
      .toBe('Pushover');
  });
});

describe('a channel’s status and the dot', () => {
  const deliveries = () => clone(deliveriesFixture.items) as NotificationDelivery[];
  const channel = channelFixture.id;
  const own = (items: NotificationDelivery[]) => new Map([[channel, items]]);

  it('is Failing from a delivery waiting to be tried again after a failed attempt, and gives the amber dot', () => {
    const items = deliveries();
    expect(channelStatus(items, channel)).toMatchObject({ state: 'failing', delivery: { sequence: 42 } });
    expect(notificationsAttention(own(items), [channel])).toEqual({ count: null, level: 'amber' });
  });

  it('is Working when the latest delivery arrived, and cancelled deliveries say nothing about the receiver', () => {
    const items = deliveries();
    const delivered = { ...items[1], sequence: 43 };
    expect(channelStatus([delivered, ...items], channel)?.state).toBe('working');
    expect(notificationsAttention(own([delivered, ...items]), [channel])).toEqual({ count: null, level: 'none' });
    const cancelled = { ...items[0], sequence: 44, state: 'failed' as const, error: 'receiver_changed' };
    expect(channelStatus([cancelled, delivered], channel)?.state).toBe('working');
    expect(channelStatus([], channel)).toBeNull();
    expect(notificationsAttention(null, [channel]).level).toBe('none');
    // Another channel's failure is not this one's.
    expect(notificationsAttention(own(items), ['other']).level).toBe('none');
  });

  it('counts what finished after the receiver was replaced, and what is still waiting by when it was queued', () => {
    const items = deliveries();
    const base = items[0].created_us;
    const after = base + 1_000;
    const failed: NotificationDelivery = { ...items[0], state: 'failed', error: 'connect', attempts: 6, created_us: base, finished_us: after - 1, next_attempt_us: null };
    expect(channelStatus([failed], channel, after)).toEqual({ state: 'changed' });
    expect(notificationsAttention(own([failed]), [channel], new Map([[channel, after]])).level).toBe('none');
    const fresh: NotificationDelivery = { ...items[1], sequence: 50, state: 'delivered', error: null, attempts: 1, created_us: after + 5, finished_us: after + 6 };
    expect(channelStatus([fresh, failed], channel, after)?.state).toBe('working');
    // Queued before the PUT's answer set the cutoff, finished after it: it went to the new receiver, so it counts.
    const crossing: NotificationDelivery = { ...failed, sequence: 51, created_us: after - 10, finished_us: after + 10 };
    expect(channelStatus([crossing], channel, after)).toMatchObject({ state: 'failing', delivery: { sequence: 51 } });
    // Waiting to be tried again: no time for its last attempt, so it counts by when it was queued until it finishes.
    const waiting: NotificationDelivery = { ...failed, sequence: 52, state: 'pending', attempts: 1, created_us: after - 10, finished_us: null, next_attempt_us: after + 60_000_000 };
    expect(channelStatus([waiting], channel, after)).toEqual({ state: 'changed' });
    expect(channelStatus([{ ...waiting, created_us: after + 10 }], channel, after)?.state).toBe('failing');
    // Another device's change, seen in the mirror, is any change of the public receiver details.
    const value = channelFixture.value as NotificationChannel;
    expect(receiverDetails(value)).toBe(receiverDetails({ ...value, name: 'Renamed' }));
    expect(receiverDetails(value)).not.toBe(receiverDetails({ ...value, token_set: !value.token_set }));
  });

  it('says a delivery’s state', () => {
    const [pending, delivered] = deliveries();
    expect(deliveryState(delivered)).toEqual({ tone: 'good', text: 'Delivered' });
    expect(deliveryState(pending)).toEqual({ tone: 'slow', text: 'Trying again' });
    expect(deliveryState({ ...pending, state: 'failed', attempts: 6, error: 'expired' })).toEqual({ tone: 'bad', text: 'Failed after 6 attempts' });
    expect(deliveryState({ ...pending, state: 'failed', attempts: 1, error: 'auth', status: 401 })).toEqual({ tone: 'bad', text: 'The receiver refused the sign-in (401)' });
  });
});

describe('Send Test’s key', () => {
  it('is asked about again only until an hour before the server forgets it', () => {
    const start = 1_000_000;
    expect(testKeyUsable(start, start + TEST_KEY_MS - 1)).toBe(true);
    expect(testKeyUsable(start, start + TEST_KEY_MS)).toBe(false);
    expect(TEST_KEY_MS).toBe(23 * 60 * 60 * 1000);
  });
});

describe('a rule’s review', () => {
  const both = (rule: NotificationRule) => rule;
  it('shows a custom schedule’s own intervals, so two different ones never read the same', () => {
    const a = { zone: BOISE, intervals: [...splitTimes({ days: ['mon', 'tue', 'wed', 'thu', 'fri'], start: 1320, end: 360 }), iv('sat', 600, 720)] };
    const b = { zone: BOISE, intervals: [iv('mon', 0, 360), iv('mon', 1260, 1440)] };
    expect(scheduleWords(a, names())).toBe('Mon–Fri 22:00 – 06:00, Sat 10:00 – 12:00');
    expect(scheduleWords(b, names())).toBe('Mon 00:00 – 06:00, Mon 21:00 – 00:00');
    expect(scheduleWords({ ...b, zone: 'Europe/London' }, names())).toBe('Mon 00:00 – 06:00, Mon 21:00 – 00:00 (Europe/London)');
    const theirs = { ...rule(), schedule: a };
    const yours = { ...rule(), schedule: b };
    const [row] = ruleReviewRows(['schedule'], theirs, yours, names());
    expect(row.theirs).not.toBe(row.yours);
  });

  it('decides Events as each admin’s whole choice, and cameras with zones, in one row each', () => {
    const theirs = both({ ...rule(), kinds: ['motion'], classes: [] });
    const yours = both({ ...rule(), kinds: [], classes: [1, 2] });
    const rows = ruleReviewRows(['classes'], theirs, yours, names());
    expect(rows).toEqual([{ key: 'events', title: 'Events', keys: ['kinds', 'classes'], theirs: 'Plain motion', yours: 'People, vehicles or animals, only people, vehicles' }]);
    const where = ruleReviewRows(['zones'], { ...rule(), zones: [] }, rule(), names());
    expect(where[0]).toMatchObject({ key: 'where', keys: ['cameras', 'zones'], theirs: 'Front porch', yours: 'Front porch; Gate zone' });
  });

  it('never gives a rule neither admin wrote when the rows are taken across', () => {
    const server = new RuleServer();
    const writer = new ItemWriter(server.adapter, context, clone(server.item));
    const draft = ruleDraft(writer);
    // Here the person chose motion; another device kept object events but set People.
    draft.edit('kinds', ['motion']);
    draft.edit('classes', []);
    const current = { version: 2, value: { ...server.item.value, kinds: [], classes: [1] } };
    const changed = draft.review(current).map((row) => row.key);
    const rows = ruleReviewRows(changed, current.value, draft.draft, names());
    expect(rows.map((row) => row.key)).toEqual(['events']);
    // Theirs for Events takes both fields from the other device.
    const perField = Object.fromEntries(rows.flatMap((row) => row.keys.map((key) => [key, 'theirs' as const])));
    draft.resolve(current, perField);
    expect(eventsOf(draft.draft)).toEqual({ kind: 'objects', classes: [1] });
  });

  it('reads a rule with both kinds and a class filter as only those object events, since motion has no classes', () => {
    expect(eventsWords({ kinds: ['object', 'motion'], classes: [1, 301] }, names().className)).toBe('People, bear');
  });

  it('names each side’s whole Events choice in the review, so two that match the same events read differently', () => {
    const objectsOnly = { ...rule(), kinds: ['object'], classes: [1] };
    const objectsAndMotion = { ...rule(), kinds: ['object', 'motion'], classes: [1] };
    // The rule list says what each matches: the same.
    expect(eventsWords(objectsOnly, names().className)).toBe(eventsWords(objectsAndMotion, names().className));
    // The review names the whole choice, with why motion's part doesn't apply.
    const [row] = ruleReviewRows(['kinds'], objectsOnly, objectsAndMotion, names());
    expect(row).toMatchObject({ key: 'events', theirs: 'People, vehicles or animals, only people', yours: 'Any event, only people (plain motion has no class, so only those objects)' });
    expect(row.theirs).not.toBe(row.yours);
    const words = (kinds: string[], classes: number[]) => ruleReviewRows(['kinds'], { ...rule(), kinds, classes }, rule(), names())[0]?.theirs;
    expect(words([], [])).toBe('People, vehicles or animals, any of them');
    expect(words(['motion'], [])).toBe('Plain motion');
    expect(words(['object', 'motion'], [])).toBe('Any event');
    expect(words(['motion'], [1])).toBe('Plain motion, only people (plain motion has no class, so this never matches)');
    expect(words(['object'], [1, 301])).toBe('People, vehicles or animals, only people, bear');
  });
});

describe('a receiver', () => {
  it('is checked before it is sent', () => {
    expect(receiverProblem({ ...emptyReceiver('webhook'), url: '' })).toBe('Enter the address.');
    expect(receiverProblem({ ...emptyReceiver('webhook'), url: 'ftp://x.test/' })).toMatch(/https/);
    expect(receiverProblem({ ...emptyReceiver('webhook'), url: 'https://user:pw@x.test/' })).toMatch(/user name/);
    expect(receiverProblem({ ...emptyReceiver('webhook'), url: 'https://x.test/hook', headers: [{ name: 'User-Agent', value: 'x' }] })).toMatch(/sets User-Agent/);
    expect(receiverProblem({ ...emptyReceiver('webhook'), url: 'https://x.test/hook', headers: [{ name: 'X-A', value: 'a\tb' }] })).toMatch(/tabs/);
    expect(receiverProblem({ ...emptyReceiver('webhook'), url: 'https://x.test/hook', headers: [{ name: 'Authorization', value: '' }] })).toBeNull();
    expect(receiverProblem({ ...emptyReceiver('ntfy'), server: 'https://ntfy.example.test', topic: 'has space' })).toMatch(/topic/);
    expect(receiverProblem({ ...emptyReceiver('ntfy'), server: 'https://ntfy.example.test', topic: 'porch_1' })).toBeNull();
    expect(receiverProblem({ ...emptyReceiver('pushover') })).toBe('Enter the application token.');
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app_123' })).toBe('Enter the user key.');
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app 123', userKey: 'user_456' })).toMatch(/application token/);
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user\t456' })).toMatch(/user key/);
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user_456', device: 'bad device' })).toMatch(/device/);
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user_456', device: 'd'.repeat(26) })).toMatch(/device/);
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user_456', priority: 2 })).toMatch(/priority/i);
    expect(receiverProblem({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user_456', device: 'iphone_1', priority: 1 })).toBeNull();
  });

  it('sends what was typed, leaving out what was left empty', () => {
    const draft = { ...emptyReceiver('webhook', ['Authorization', 'X-Extra']), url: ' https://x.test/hook ', signingSecret: 's' };
    draft.headers[0].value = 'Bearer t';
    expect(receiverSettings(draft)).toEqual({ url: 'https://x.test/hook', headers: [{ name: 'Authorization', value: 'Bearer t' }], signing_secret: 's' });
    expect(receiverSettings({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user_456' }))
      .toEqual({ application_token: 'app_123', user_key: 'user_456' });
    expect(receiverSettings({ ...emptyReceiver('pushover'), applicationToken: 'app_123', userKey: 'user_456', device: ' iphone_1 ', priority: -1 }))
      .toEqual({ application_token: 'app_123', user_key: 'user_456', device: 'iphone_1', priority: -1 });
  });

  it('MQTT: asks for a broker, keeps a saved password only for the same login, and sends no picture topic left empty', () => {
    const draft = emptyReceiver('mqtt');
    expect(receiverProblem(draft)).toMatch(/broker’s address/);
    draft.mqtt.host = 'mqtt://homeassistant.local';
    expect(receiverProblem(draft)).toMatch(/without mqtt/);
    draft.mqtt.host = ' homeassistant.local ';
    expect(receiverProblem(draft)).toBeNull();
    draft.mqtt.password = 'pw';
    expect(receiverProblem(draft)).toMatch(/user name/);
    draft.mqtt.username = 'cameras';
    expect(receiverSettings(draft)).toEqual({ mqtt: {
      host: 'homeassistant.local', port: 1883, tls: false, username: 'cameras', password: 'pw',
      topic: 'cameras/alerts', picture_topic: 'cameras/alerts/picture', keep_picture: false,
    } });
    draft.mqtt.topic = 'cameras/#';
    expect(receiverProblem(draft)).toMatch(/# or \+/);

    const saved = {
      host: 'homeassistant.local', port: 8883, tls: true, username: 'cameras', password_set: true,
      topic: 'cameras/alerts', picture_topic: 'cameras/alerts/picture', keep_picture: true,
    };
    const edit = { ...emptyReceiver('mqtt'), mqtt: editMqtt(saved) };
    expect(receiverProblem(edit, { mqtt: saved })).toBeNull();
    expect(receiverSettings({ ...edit, mqtt: { ...edit.mqtt, pictureTopic: '' } }).mqtt).toEqual({
      host: 'homeassistant.local', port: 8883, tls: true, username: 'cameras', topic: 'cameras/alerts', keep_picture: false,
    });
    expect(receiverProblem({ ...edit, mqtt: withTls(edit.mqtt, false) }, { mqtt: saved })).toMatch(/password again/);
    expect(withTls(edit.mqtt, false).port).toBe(1883);
    expect(withTls({ ...edit.mqtt, port: 9000 }, false).port).toBe(9000);
  });

  it('offers MQTT only on a server that can send to it, and has a name for a kind this page doesn’t know', () => {
    expect(channelKinds([]).map((kind) => kind.value)).toEqual(['email', 'pushover', 'ntfy', 'webhook']);
    expect(channelKinds(['notifications.mqtt.v1']).at(-1)).toEqual({ value: 'mqtt', label: 'MQTT' });
    expect(kindWords('later' as ChannelType)).toBe('Another kind');
  });

  it('says which secrets set now are cleared when left empty', () => {
    const webhook: NotificationChannel = { name: 'HA', type: 'webhook', header_names: ['Authorization'], signing_secret_set: true, token_set: false };
    expect(clearedWords(webhook, emptyReceiver('webhook', ['Authorization'])))
      .toBe('The Authorization header and the signing secret are set now. Left empty, they’re cleared.');
    const kept = emptyReceiver('webhook', ['Authorization']);
    kept.headers[0].value = 'x';
    kept.signingSecret = 'y';
    expect(clearedWords(webhook, kept)).toBeNull();
    expect(clearedWords(channelFixture.value as NotificationChannel, emptyReceiver('webhook'))).toBe('The token is set now. Changing the kind clears them.');
    const pushover: NotificationChannel = { name: 'Phone', type: 'pushover', header_names: [], signing_secret_set: false, token_set: false };
    expect(clearedWords(pushover, emptyReceiver('ntfy'))).toBe('The application token and the user key are set now. Changing the kind clears them.');
  });
});

describe('the deliveries feed', () => {
  afterEach(() => { vi.useRealTimers(); });

  const CHANNEL = channelFixture.id;
  const failing = () => clone(deliveriesFixture.items) as NotificationDelivery[];
  const other = (sequence: number): NotificationDelivery => ({ ...failing()[1], sequence, channel_id: 'another-channel', state: 'delivered', error: null });

  /** A session with what the feed reads: role, access, the event socket, the mirror's channels and the deliveries route. */
  function fakeSession(role: 'admin' | 'viewer' = 'admin') {
    const recorder = writable({ info: {}, session: { role, principal_id: 'p1' } });
    const access = writable<'current' | 'checking' | 'check-failed'>('current');
    const connection = writable({ down: false, retryAt: null });
    const channel = (value: NotificationChannel, version = 1) => ({ kinds: new Map([['notification_channel', new Map([[CHANNEL, { id: CHANNEL, version, resource: { kind: 'notification_channel', data: value } }]])]]) });
    const entries = writable(channel(channelFixture.value as NotificationChannel));
    const reads: { channel: string | null; limit: number; signal?: AbortSignal }[] = [];
    let answer: (query: { channel_id?: string | null; limit?: number | null }) => Result<{ items: NotificationDelivery[] }> = (query) =>
      ok({ items: query.channel_id ? failing() : Array.from({ length: query.limit ?? 20 }, (_, i) => other(1000 - i)) });
    let hold: Promise<void> | null = null;
    let holdWhen: ((query: { channel_id?: string | null }) => boolean) | null = null;
    const client = {
      notificationDeliveries: async (query: { channel_id?: string | null; limit?: number | null }, signal?: AbortSignal) => {
        reads.push({ channel: query.channel_id ?? null, limit: query.limit ?? 50, signal });
        if (hold && (!holdWhen || holdWhen(query))) await hold;
        return answer(query);
      },
    };
    const checks: number[] = [];
    const visibility = Object.assign(new EventTarget(), { visibilityState: 'visible' });
    /** The session's sign-in generation: null while nobody is signed in. */
    const signIn = writable<number | null>(1);
    const session = {
      subscribe: signIn.subscribe, signInGeneration: () => get(signIn),
      recorder, access, connection, entries, client,
      checkAccess: async () => { checks.push(1); access.set('checking'); },
      serverNowUs: () => Date.now() * 1000,
    } as unknown as SessionStore;
    return {
      session, reads, checks, access, connection, entries, visibility, channel, signIn,
      answer: (next: typeof answer) => { answer = next; },
      /** Holds the answers to the reads `when` picks (every read when absent) until `until` settles. */
      hold: (until: Promise<void> | null, when: ((query: { channel_id?: string | null }) => boolean) | null = null) => { hold = until; holdWhen = when; },
      setVisible: (visible: boolean) => {
        visibility.visibilityState = visible ? 'visible' : 'hidden';
        visibility.dispatchEvent(new Event('visibilitychange'));
      },
    };
  }

  it('reads once as it starts, each channel’s own deliveries with every channel’s newest, and a refresh while it is out is that read', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const levels: string[] = [];
    const stop = notificationsAttentionFor(fake.session).subscribe((attention) => levels.push(attention.level));
    // The page opening asks for a read while the first is out: still one poll.
    feed.refresh();
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads.map((read) => [read.channel, read.limit])).toEqual([[null, RECENT_LIMIT], [CHANNEL, CHANNEL_LIMIT]]);
    // Every channel's newest are another channel's, so only the channel's own read can show its failure.
    expect(levels.at(-1)).toBe('amber');
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    expect(fake.reads).toHaveLength(4);
    fake.connection.set({ down: true, retryAt: null });
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    // Nothing is read while the server isn't answering, and one poll when it answers again.
    expect(fake.reads).toHaveLength(4);
    fake.connection.set({ down: false, retryAt: null });
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads).toHaveLength(6);
    stop();
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 3);
    expect(fake.reads).toHaveLength(6);
  });

  it('reads nothing in a hidden tab, and hiding it cancels a read that is out', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    fake.setVisible(false);
    const stop = deliveriesFor(fake.session, { visibility: fake.visibility }).subscribe(() => {});
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 2);
    expect(fake.reads).toHaveLength(0);
    let release!: () => void;
    fake.hold(new Promise((done) => { release = done; }));
    fake.setVisible(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads).toHaveLength(2);
    fake.setVisible(false);
    expect(fake.reads.every((read) => read.signal?.aborted)).toBe(true);
    release();
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 2);
    expect(fake.reads).toHaveLength(2);
    stop();
  });

  it('follows live access: nothing while it is checked, no dot, and a 403 asks the session to check it and stops', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    fake.access.set('checking');
    const levels: string[] = [];
    const stop = notificationsAttentionFor(fake.session).subscribe((attention) => levels.push(attention.level));
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    expect(fake.reads).toHaveLength(0);
    fake.access.set('current');
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads).toHaveLength(2);
    expect(levels.at(-1)).toBe('amber');
    fake.answer(() => fail(403, { code: 'forbidden', message: 'Forbidden.', current_version: null, field: null } as ApiError));
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    expect(fake.checks).toHaveLength(1);
    expect(levels.at(-1)).toBe('none');
    const after = fake.reads.length;
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 2);
    expect(fake.reads).toHaveLength(after);
    stop();
  });

  it('belongs to one sign-in: an answer from before another sign-in is never shown, and the feed starts again empty', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const seen: Deliveries[] = [];
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const stop = feed.subscribe((deliveries) => seen.push(deliveries));
    await vi.advanceTimersByTimeAsync(0);
    expect(seen.at(-1)?.recent?.length).toBe(RECENT_LIMIT);
    // A read is out when the sign-in ends (a 401): it is cancelled, and nothing is read while nobody is signed in.
    let release!: () => void;
    fake.hold(new Promise((resolve) => { release = resolve; }));
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    const held = fake.reads.at(-1);
    fake.signIn.set(null);
    expect(held?.signal?.aborted).toBe(true);
    expect(seen.at(-1)?.allowed).toBe(false);
    fake.hold(null);
    release();
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 2);
    const whileOut = fake.reads.length;
    // Someone signs in (another generation): what the earlier sign-in read is gone before the first new read answers.
    fake.answer(() => ok({ items: [] }));
    fake.signIn.set(2);
    expect(seen.at(-1)?.recent).toBeNull();
    expect(seen.at(-1)?.byChannel).toBeNull();
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads.length).toBe(whileOut + 2);
    expect(seen.at(-1)?.byChannel?.get(CHANNEL)).toEqual([]);
    stop();
  });

  it('shows no dot while the page is hidden, from figures read before', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    deliveriesFor(fake.session, { visibility: fake.visibility });
    const levels: string[] = [];
    const stop = notificationsAttentionFor(fake.session).subscribe((attention) => levels.push(attention.level));
    await vi.advanceTimersByTimeAsync(0);
    expect(levels.at(-1)).toBe('amber');
    fake.setVisible(false);
    expect(levels.at(-1)).toBe('none');
    const reads = fake.reads.length;
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 2);
    expect(fake.reads).toHaveLength(reads);
    expect(levels.at(-1)).toBe('none');
    // Visible again: read at once, and the dot from what that read finds.
    fake.setVisible(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.reads).toHaveLength(reads + 2);
    expect(levels.at(-1)).toBe('amber');
    stop();
  });

  it('acts on a 403 as it arrives: the access check starts and the rest of the poll is cancelled', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const stop = feed.subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    // The next poll: Recent answers 403 at once, the channel's own read is held.
    fake.answer((query) => (query.channel_id ? ok({ items: [] }) : fail(403, { code: 'forbidden', message: 'Forbidden.', current_version: null, field: null } as ApiError)));
    let release!: () => void;
    fake.hold(new Promise((done) => { release = done; }), (query) => !!query.channel_id);
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    const held = fake.reads.at(-1)!;
    expect(held.channel).toBe(CHANNEL);
    expect(fake.checks).toHaveLength(1);
    expect(held.signal?.aborted).toBe(true);
    expect(get(feed).failed).toBe(true);
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(fake.checks).toHaveLength(1);
    stop();
  });

  it('reads nothing for a viewer', async () => {
    vi.useFakeTimers();
    const fake = fakeSession('viewer');
    const stop = deliveriesFor(fake.session, { visibility: fake.visibility }).subscribe(() => {});
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS * 2);
    expect(fake.reads).toHaveLength(0);
    stop();
  });

  it('keeps Show All up to date through the same polls, and an older answer never replaces a newer one', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const seen: Deliveries[] = [];
    const stop = feed.subscribe((value) => seen.push(value));
    await vi.advanceTimersByTimeAsync(0);
    let release!: () => void;
    fake.hold(new Promise((done) => { release = done; }));
    const close = feed.showAll();
    // Closed and opened again while the first wide read is out: that read is cancelled.
    close();
    const again = feed.showAll();
    expect(fake.reads.filter((read) => read.limit === DELIVERIES_ALL).length).toBe(2);
    expect(fake.reads.filter((read) => read.limit === DELIVERIES_ALL)[0].signal?.aborted).toBe(true);
    fake.hold(null);
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(seen.at(-1)?.recentLimit).toBe(DELIVERIES_ALL);
    expect(seen.at(-1)?.recent).toHaveLength(DELIVERIES_ALL);
    // While it is open, the polls go on asking for all of them.
    await vi.advanceTimersByTimeAsync(DELIVERIES_POLL_MS);
    expect(fake.reads.at(-2)?.limit).toBe(DELIVERIES_ALL);
    again();
    await vi.advanceTimersByTimeAsync(0);
    expect(seen.at(-1)?.recentLimit).toBe(RECENT_LIMIT);
    stop();
  });

  it('marks an expanded answer with its own opening of Show All: reopened, a failed read leaves the older expansion unmarked', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const stop = feed.subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    expect(get(feed).recentOpening).toBeNull();
    // Opened: 500 rows come back for this opening.
    const first = feed.showAll();
    await vi.advanceTimersByTimeAsync(0);
    expect(get(feed)).toMatchObject({ recentOpening: first.opening, failed: false });
    expect(get(feed).recent).toHaveLength(DELIVERIES_ALL);
    // Closed, and opened again before the compact read answers; the new expanded read fails.
    let release!: () => void;
    fake.hold(new Promise((done) => { release = done; }));
    first();
    fake.answer((query) => (query.channel_id ? ok({ items: [] }) : fail(500, { code: 'internal', message: 'Internal.', current_version: null, field: null } as ApiError)));
    const second = feed.showAll();
    expect(second.opening).not.toBe(first.opening);
    fake.hold(null);
    release();
    await vi.advanceTimersByTimeAsync(0);
    // The older expansion's rows are still held, but marked as the first opening's: the page shows the compact rows and the failure line.
    expect(get(feed)).toMatchObject({ recentOpening: first.opening, failed: true });
    second();
    stop();
  });

  it('starts a channel’s status again when its receiver is replaced here or seen replaced in the mirror', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const levels: string[] = [];
    const stop = notificationsAttentionFor(fake.session).subscribe((attention) => levels.push(attention.level));
    await vi.advanceTimersByTimeAsync(0);
    expect(levels.at(-1)).toBe('amber');
    // Another device replaced it: its public details changed in the mirror.
    const value = channelFixture.value as NotificationChannel;
    fake.entries.set(fake.channel({ ...value, token_set: !value.token_set }, 2));
    await vi.advanceTimersByTimeAsync(0);
    expect(levels.at(-1)).toBe('none');
    const state = get(feed);
    expect(channelStatus(state.byChannel?.get(CHANNEL) ?? [], CHANNEL, state.since.get(CHANNEL) ?? null)).toEqual({ state: 'changed' });
    stop();
    // Replaced here, with nothing in the mirror to tell: the same.
    const here = fakeSession();
    const hereFeed = deliveriesFor(here.session, { visibility: here.visibility });
    const stopHere = hereFeed.subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    vi.advanceTimersByTime(1);
    hereFeed.receiverReplaced(CHANNEL, 2);
    expect(get(hereFeed).since.has(CHANNEL)).toBe(true);
    stopHere();
  });

  it('moves a cutoff once per replacement, whether the mirror or this client’s PUT answer tells it first', async () => {
    vi.useFakeTimers();
    const value = channelFixture.value as NotificationChannel;
    // The mirror first, then the PUT's answer for the same version: the cutoff stays where the mirror put it.
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const stop = feed.subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    fake.entries.set(fake.channel({ ...value, token_set: !value.token_set }, 2));
    const first = get(feed).since.get(CHANNEL);
    expect(first).toBeDefined();
    await vi.advanceTimersByTimeAsync(5_000);
    feed.receiverReplaced(CHANNEL, 2);
    expect(get(feed).since.get(CHANNEL)).toBe(first);
    stop();
    // The PUT's answer first, then the mirror's event for it: the same.
    const other = fakeSession();
    const otherFeed = deliveriesFor(other.session, { visibility: other.visibility });
    const stopOther = otherFeed.subscribe(() => {});
    await vi.advanceTimersByTimeAsync(0);
    otherFeed.receiverReplaced(CHANNEL, 2);
    const put = get(otherFeed).since.get(CHANNEL);
    await vi.advanceTimersByTimeAsync(5_000);
    other.entries.set(other.channel({ ...value, token_set: !value.token_set }, 2));
    expect(get(otherFeed).since.get(CHANNEL)).toBe(put);
    // A later replacement moves it again.
    otherFeed.receiverReplaced(CHANNEL, 3);
    expect(get(otherFeed).since.get(CHANNEL)).toBeGreaterThan(put!);
    stopOther();
  });

  it('keeps a receiver cutoff to the sign-in that set it: after leaving Settings and another admin signing in, none applies', async () => {
    vi.useFakeTimers();
    const fake = fakeSession();
    const feed = deliveriesFor(fake.session, { visibility: fake.visibility });
    const levels: string[] = [];
    let stop = notificationsAttentionFor(fake.session).subscribe((attention) => levels.push(attention.level));
    await vi.advanceTimersByTimeAsync(0);
    expect(levels.at(-1)).toBe('amber');
    feed.receiverReplaced(CHANNEL, 2);
    expect(levels.at(-1)).toBe('none');
    // Leaving Settings: the feed loses its last subscriber. Then the sign-in ends and another admin signs in.
    stop();
    fake.signIn.set(null);
    fake.signIn.set(2);
    stop = notificationsAttentionFor(fake.session).subscribe((attention) => levels.push(attention.level));
    expect(get(feed).since.size).toBe(0);
    await vi.advanceTimersByTimeAsync(0);
    // The channel's failure, which the earlier admin's cutoff would have hidden, shows.
    expect(levels.at(-1)).toBe('amber');
    stop();
  });
});

it('describes a TLS failure even if the receiver never offered a secure connection', () => {
  expect(failureWords('tls')).toBe('Couldn’t establish a secure connection to the receiver.');
});
