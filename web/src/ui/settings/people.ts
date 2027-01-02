// Settings → People: what the People page and a person's page say, and the changes they
// make, as plain TypeScript so they are tested without a browser. A person is a `/users` item; their grants are saved
// one camera at a time through the save engine (`engine.ts`), each grant compared by camera ID. Signing in a new
// device and new keys are secret-issuing actions: their secrets live only in the sheet that shows them.
import type { Grant, Invitation, PrincipalToken, PutGrant, PutUser, Role, User } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { resources, type MirrorState } from '../../lib/sw/mirror';
import type { Held, People } from '../accounts';
import type { CatalogCamera } from '../cameras';
import type { ActionOutcome, Baseline, Change, Fields, Invocation, ItemWriter, Outcome } from './engine';
import { formatTime } from '../timeline/timezone';
import { grantKey, pathField } from './fields';
import { actionLine, NOT_ANSWERING, NOT_ANSWERING_DETAIL, outcomeLine, SAVING, unclearText, UNCONFIRMED, type RowLine } from './lines';
import { capital, namesText } from '../words';

export type { Held, People };

/** One camera's rights, as the person's page shows them: all false when the person has no grant for it. */
export type Rights = { readonly live: boolean; readonly playback: boolean; /** To hear it: seeing it doesn't include that. */ readonly sound: boolean; /** To talk through it: hearing it doesn't include that. */ readonly talk: boolean };
export const NO_RIGHTS: Rights = { live: false, playback: false, sound: false, talk: false };

/** A person's rights to one camera. */
export function rightsOf(grants: readonly Grant[] | null | undefined, cameraId: string): Rights {
  const grant = grants?.find((each) => each.camera_id === cameraId);
  return grant ? { live: grant.live, playback: grant.playback, sound: grant.sound === true, talk: grant.talk === true } : NO_RIGHTS;
}

/**
 * Fields of a person for the save engine: `name`, `role`, and `grants.<camera ID>` as that camera's rights, so a
 * grant with no right and no grant read the same, and another camera's grant changing is not a conflict.
 */
export const userFields: Fields<User> = (value, key) => {
  const grant = /^grants\.(.+)$/.exec(key);
  if (grant) return rightsOf(value.grants, grant[1]);
  // The server leaves out a right that is off.
  if (key === 'can_switch_mode') return Boolean(value.can_switch_mode);
  if (key === 'may_send_links') return Boolean(value.may_send_links);
  return pathField(value, key);
};

/** Hearing goes with something to see: a camera that can't be seen can't be heard. Nor talked through by who can't see it live. */
export const soundWithPicture = (rights: Rights): Rights => ({ ...rights, sound: rights.sound && (rights.live || rights.playback), talk: rights.talk && rights.live });

/** The person with one camera's right set: a camera left with no right leaves the list; other grants stay as they are. */
export function setRight(user: User, cameraId: string, which: keyof Rights, on: boolean): User {
  const next = soundWithPicture({ ...rightsOf(user.grants, cameraId), [which]: on });
  const others = user.grants.filter((grant) => grant.camera_id !== cameraId);
  const at = user.grants.findIndex((grant) => grant.camera_id === cameraId);
  if (!next.live && !next.playback) return { ...user, grants: others };
  const grant: Grant = { camera_id: cameraId, live: next.live, playback: next.playback, ...(next.sound && { sound: true }), ...(next.talk && { talk: true }) };
  const grants = [...user.grants];
  if (at === -1) grants.push(grant);
  else grants[at] = grant;
  return { ...user, grants };
}

/** A checkbox in What … can see: one camera's grant, saved at once. */
export function rightChange(cameraId: string, which: keyof Rights, on: boolean): Change<User> {
  return { fields: [grantKey(cameraId)], apply: (user) => setRight(user, cameraId, which, on) };
}

export function nameChange(name: string): Change<User> {
  return { fields: ['name'], apply: (user) => ({ ...user, name }) };
}

/** Can switch Home and Away: the right of somebody who isn't an administrator. */
export function switchModeChange(on: boolean): Change<User> {
  return { fields: ['can_switch_mode'], apply: (user) => ({ ...user, can_switch_mode: on }) };
}
export const switchModeSay = (user: User): string => (user.can_switch_mode ? 'on' : 'off');

/** Can send clips with a link: the same. */
export function sendLinksChange(on: boolean): Change<User> {
  return { fields: ['may_send_links'], apply: (user) => ({ ...user, may_send_links: on }) };
}
export const sendLinksSay = (user: User): string => (user.may_send_links ? 'on' : 'off');

export function roleChange(role: Role): Change<User> {
  return { fields: ['role'], apply: (user) => ({ ...user, role }) };
}

/** The body of `PUT /users/{id}`: the writable fields only (writes are closed; reads may carry more). */
export function putUserBody(user: User): PutUser {
  return {
    name: user.name,
    ...(user.email === undefined ? {} : { email: user.email }),
    role: user.role,
    grants: user.grants.map(({ camera_id, live, playback, sound, talk }) => ({ camera_id, live, playback, ...(sound && { sound }), ...(talk && { talk }) })),
    ...(user.can_switch_mode === undefined ? {} : { can_switch_mode: user.can_switch_mode }),
    ...(user.may_send_links === undefined ? {} : { may_send_links: user.may_send_links }),
  };
}

/**
 * One camera's rights in words, for a row's line: "live and recordings", "live only", "recordings only", "no access",
 * and with hearing it or talking through it "live and sound", "live, recordings, sound and talk".
 */
export function rightsWords(rights: Rights): string {
  const seen = [...(rights.live ? ['live'] : []), ...(rights.playback ? ['recordings'] : [])];
  const more = [...(rights.sound && seen.length ? ['sound'] : []), ...(rights.talk && rights.live ? ['talk'] : [])];
  if (more.length) return namesText([...seen, ...more]);
  if (rights.live && rights.playback) return 'live and recordings';
  if (rights.live) return 'live only';
  if (rights.playback) return 'recordings only';
  return 'no access';
}

const RIGHT_NAMES: Readonly<Record<keyof Rights, string>> = { live: 'Live', playback: 'Recordings', sound: 'Sound', talk: 'Talk' };

/**
 * The line a grant checkbox leaves when the same camera's grant changed elsewhere: what it is now,
 * and a button naming the exact change ("Turn off Recordings for Front porch") with what that change leaves on the
 * current grant ("Front porch will have: no access"). The button resubmits that one change on the current version.
 * Null for any other outcome.
 */
export function grantConflictLine(outcome: Outcome<User>, box: GrantBox): RowLine | null {
  if (outcome.kind !== 'conflict') return null;
  return grantLineFor(outcome.current, box);
}

/** One checkbox: its camera (by ID and name), which right, and whether it was turned on. */
export type GrantBox = { readonly cameraId: string; readonly camera: string; readonly which: keyof Rights; readonly on: boolean };

/**
 * The conflict line for `box` against `current`, the person as the server has them: worked out again whenever they
 * change before the button is pressed, so its preview is always of the version it would be sent against.
 * When the change already holds, it says so and has no button.
 */
export function grantLineFor(current: { readonly value: User } | null, box: GrantBox): RowLine {
  if (!current) return { tone: 'slow', text: 'Changed on another device a moment ago, so your change wasn’t made.' };
  const theirs = rightsWords(rightsOf(current.value.grants, box.cameraId));
  const result = rightsWords(rightsOf(setRight(current.value, box.cameraId, box.which, box.on).grants, box.cameraId));
  if (result === theirs) return { tone: 'slow', text: `Changed on another device a moment ago, to ${theirs}, as you wanted.` };
  const verb = box.on ? 'turn on' : 'turn off';
  return {
    tone: 'slow',
    text: `Changed on another device a moment ago, to ${theirs}, so your change wasn’t made. If you still ${verb} ${RIGHT_NAMES[box.which]}, ${box.camera} will have: ${result}.`,
    action: { label: `${capital(verb)} ${RIGHT_NAMES[box.which]} for ${box.camera}`, kind: 'change-to' },
  };
}

export const ROLE_NAMES: Readonly<Record<Role, string>> = { admin: 'Admin', viewer: 'Viewer' };

const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

/** People as the list shows them: admins first, then by name. */
export function sortPeople(users: Iterable<Held<User>>): Held<User>[] {
  return [...users].sort((a, b) => (a.value.role === b.value.role ? 0 : a.value.role === 'admin' ? -1 : 1)
    || byName.compare(a.value.name, b.value.name) || (a.id < b.id ? -1 : 1));
}

/** "Front porch", "Front porch and Carport", "Front porch, Carport and Barn", or "4 cameras". */
export function cameraList(names: readonly string[]): string {
  if (names.length > 3) return `${names.length} cameras`;
  return namesText(names);
}

/** Who may hear a camera, or talk through it, beyond the admins, for its page: "Sam", "Sam and Alex", "4 people" or "Admins only". */
export function allowedNames(state: MirrorState | null, cameraId: string, right: 'sound' | 'talk'): string {
  const users = state ? resources(state, 'user').map(({ resource }) => resource.data) : [];
  const names = users.filter((user) => user.role !== 'admin' && soundWithPicture(rightsOf(user.grants, cameraId))[right]).map((user) => user.name).sort(byName.compare);
  if (!names.length) return 'Admins only';
  return names.length > 3 ? `${names.length} people` : namesText(names);
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** "1 device", "3 devices", "no devices". */
function deviceCount(n: number): string {
  return n === 0 ? 'no devices' : plural(n, 'device', 'devices');
}

/** The cameras of the catalog this grant list gives a right to, by name, in the catalog's order. */
function granted(grants: readonly Grant[] | null | undefined, catalog: readonly CatalogCamera[], which: keyof Rights): string[] {
  return catalog.filter((camera) => rightsOf(grants, camera.id)[which]).map((camera) => camera.name);
}

/**
 * What a person can see, for their row in People: an admin "Every camera, live and recordings, and all settings
 * · 3 devices"; a viewer "Live: 7 cameras · Recordings: 5 cameras · 1 device" or "Live: Front porch · no recordings ·
 * 1 device". Only cameras still on the server count (a grant for a removed camera grants nothing).
 */
export function personSummary(user: User, catalog: readonly CatalogCamera[], devices: number): string {
  if (user.role === 'admin') return `Every camera, live and recordings, and all settings · ${deviceCount(devices)}`;
  const live = granted(user.grants, catalog, 'live');
  const playback = granted(user.grants, catalog, 'playback');
  const part = (names: string[], label: string, none: string) => {
    if (!names.length) return none;
    return `${label}: ${names.length === 1 ? names[0] : `${names.length} cameras`}`;
  };
  const sound = granted(user.grants, catalog, 'sound'), talk = granted(user.grants, catalog, 'talk');
  if (!live.length && !playback.length) return `No cameras yet · ${deviceCount(devices)}`;
  return `${part(live, 'Live', 'no live view')} · ${part(playback, 'Recordings', 'no recordings')}${sound.length ? ` · ${part(sound, 'Sound', '')}` : ''}${talk.length ? ` · ${part(talk, 'Talk', '')}` : ''} · ${deviceCount(devices)}`;
}

/** A key's cameras: "Front porch and Carport: live; Carport: recordings", or "No cameras". */
export function keyScope(grants: readonly Grant[] | null | undefined, catalog: readonly CatalogCamera[]): string {
  const live = granted(grants, catalog, 'live');
  const playback = granted(grants, catalog, 'playback');
  const parts: string[] = [];
  if (live.length) parts.push(`${cameraList(live)}: live`);
  if (playback.length) parts.push(`${cameraList(playback)}: recordings`);
  const sound = granted(grants, catalog, 'sound');
  if (sound.length) parts.push(`${cameraList(sound)}: sound`);
  return parts.length ? parts.join('; ') : 'No cameras';
}

/** The server's time zone, or UTC when it isn't known or this browser doesn't have it; never the browser's own. */
function zoneOrUtc(timeZone: string | undefined): string {
  try {
    return new Intl.DateTimeFormat('en-GB', { timeZone: timeZone || 'UTC' }).resolvedOptions().timeZone;
  } catch {
    return 'UTC';
  }
}

/**
 * "3 Dec", in the server's time zone (every time in Spywake is shown in it); with the year when it isn't this year's.
 * Both times are the server's, in µs.
 */
export function shortDate(us: number, nowUs: number, timeZone: string | undefined): string {
  const zone = zoneOrUtc(timeZone);
  const year = (at: number) => new Intl.DateTimeFormat('en-GB', { year: 'numeric', timeZone: zone }).format(at / 1000);
  const withYear = year(us) !== year(nowUs);
  return new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', ...(withYear ? { year: 'numeric' } : {}), timeZone: zone })
    .format(us / 1000);
}

/** When a device or key signs out or expires: "signs out 8 Jan", "expired 2 Jan", or nothing without an expiry. */
function expiry(token: PrincipalToken, nowUs: number, timeZone: string | undefined, future: string, past: string): string | null {
  const at = token.expires_us;
  if (at === null || at === undefined) return null;
  return `${at <= nowUs ? past : future} ${shortDate(at, nowUs, timeZone)}`;
}

/**
 * A device's line: "Sam · added 9 Dec · signs out 8 Jan"; the person's name is left out on their own page.
 * `parent` names the device whose app opened this browser session.
 */
export function deviceHelp(device: PrincipalToken, person: string | null, nowUs: number, timeZone: string | undefined,
  parent: string | null = null): string {
  return [person, parent && `Opened from ${parent}`, `added ${shortDate(device.created_us, nowUs, timeZone)}`, expiry(device, nowUs, timeZone, 'signs out', 'signed out')]
    .filter((part): part is string => !!part).join(' · ');
}

/** A key's line: "Alex · Front porch and Carport: live; Carport: recordings · made 12 Dec · expires 12 Jun". */
export function keyHelp(key: PrincipalToken, person: string, catalog: readonly CatalogCamera[], nowUs: number,
  timeZone: string | undefined): string {
  return [person, keyScope(key.grants, catalog), `made ${shortDate(key.created_us, nowUs, timeZone)}`,
    expiry(key, nowUs, timeZone, 'expires', 'expired')].filter((part): part is string => !!part).join(' · ');
}

/** Devices as the list shows them: this device first, then by person, newest first within each. */
export function sortDevices(devices: Iterable<Held<PrincipalToken>>, people: ReadonlyMap<string, Held<User>>,
  thisDevice: string | null): Held<PrincipalToken>[] {
  const name = (device: Held<PrincipalToken>) => people.get(device.value.user_id)?.value.name ?? '';
  return [...devices].sort((a, b) => (a.id === thisDevice ? -1 : b.id === thisDevice ? 1 : 0)
    || byName.compare(name(a), name(b)) || b.value.created_us - a.value.created_us || (a.id < b.id ? -1 : 1));
}

/** Keys as the list shows them: by name, then newest first. */
export function sortKeys(keys: Iterable<Held<PrincipalToken>>): Held<PrincipalToken>[] {
  return [...keys].sort((a, b) => byName.compare(a.value.name, b.value.name) || b.value.created_us - a.value.created_us
    || (a.id < b.id ? -1 : 1));
}

/** A person's devices. */
export function devicesOf(people: People, userId: string): Held<PrincipalToken>[] {
  return [...people.devices.values()].filter((device) => device.value.user_id === userId);
}

/** What Remove Person… says goes with them (their devices and keys go at once: api.md, DELETE /users). */
export function removeWords(name: string, devices: number, keys: number): string {
  const parts: string[] = [];
  if (devices) parts.push(devices === 1 ? 'their device is signed out' : `their ${devices} devices are signed out`);
  if (keys) parts.push(keys === 1 ? 'their key is revoked' : `their ${keys} keys are revoked`);
  const then = parts.length ? ` ${parts.join(' and ').replace(/^t/, 'T')} at once.` : '';
  return `${name} can’t use this server any more.${then}`;
}

/** The devices and keys Remove Person… was confirmed with, by ID. */
export type Figures = { readonly devices: readonly string[]; readonly keys: readonly string[] };

export function figuresOf(people: People, userId: string): Figures {
  const ids = (tokens: ReadonlyMap<string, Held<PrincipalToken>>) => [...tokens.values()]
    .filter((token) => token.value.user_id === userId).map((token) => token.id).sort();
  return { devices: ids(people.devices), keys: ids(people.keys) };
}

type TokenPage = { readonly items: readonly Held<PrincipalToken>[]; readonly next_cursor?: string | null };
type TokenLister = (page: { readonly limit: number; readonly cursor?: string }, signal: AbortSignal) => Promise<Result<TokenPage>>;
/** What a read belongs to (`owner.ts`'s `Confirmation`, or a sheet's lifetime): it stops when this ends. */
type ReadLife = { readonly alive: boolean; readonly signal: AbortSignal };

/**
 * `userId`'s devices or keys on the server, every page: each page is asked for only
 * while `life` lasts, with its signal, and an answer after it ended is dropped (`stopped`). Null when a page can't be
 * read.
 */
export async function readTokens(list: TokenLister, userId: string, life: ReadLife): Promise<Held<PrincipalToken>[] | null | 'stopped'> {
  const found: Held<PrincipalToken>[] = [];
  let cursor: string | undefined;
  for (let pages = 0; pages < 100; pages++) {
    if (!life.alive) return 'stopped';
    const page = await list(cursor ? { limit: 200, cursor } : { limit: 200 }, life.signal);
    if (!life.alive) return 'stopped';
    if (!page.ok) return null;
    for (const item of page.value.items) if (item.value.user_id === userId) found.push(item);
    cursor = page.value.next_cursor ?? undefined;
    if (!cursor) return found;
  }
  return null;
}

/** The IDs of what `readTokens` reads, sorted. */
export async function readTokenIds(list: TokenLister, userId: string, life: ReadLife): Promise<string[] | null | 'stopped'> {
  const tokens = await readTokens(list, userId, life);
  return Array.isArray(tokens) ? tokens.map((token) => token.id).sort() : tokens;
}

/**
 * Reads the person's devices and keys from the server (`GET /devices`, `GET /keys`, every page), just before Remove
 * Person… is sent. Null when either can't be read; `stopped` when `life` ended.
 */
export async function readFigures(devices: TokenLister, keys: TokenLister, userId: string, life: ReadLife): Promise<Figures | null | 'stopped'> {
  const [d, k] = await Promise.all([readTokenIds(devices, userId, life), readTokenIds(keys, userId, life)]);
  if (d === 'stopped' || k === 'stopped' || !life.alive) return 'stopped';
  return d && k ? { devices: d, keys: k } : null;
}

/** The same devices and keys. */
export function sameFigures(a: Figures, b: Figures): boolean {
  const same = (x: readonly string[], y: readonly string[]) => x.length === y.length && [...x].sort().every((id, i) => id === [...y].sort()[i]);
  return same(a.devices, b.devices) && same(a.keys, b.keys);
}

/**
 * Whether an admin other than `leaving` has a device signed in now: when the last admin with one is
 * demoted or removed, the confirmation warns (`NO_ADMIN_DEVICE`). The server's own rule counts admin accounts only.
 */
export function otherAdminSignedIn(people: People, leaving: string, nowUs: number): boolean {
  const admins = new Set([...people.users.values()].filter((user) => user.value.role === 'admin' && user.id !== leaving).map((user) => user.id));
  return [...people.devices.values()].some((device) => admins.has(device.value.user_id)
    && (device.value.expires_us === null || device.value.expires_us === undefined || device.value.expires_us > nowUs));
}

export const NO_ADMIN_DEVICE = 'No other admin has a signed-in device. Until one signs in, nobody can change this server’s settings from a browser; the server’s computer can still sign one in.';

/** How long a new key lasts. */
export const KEY_EXPIRY = [
  { id: 'never', label: 'Never', days: null },
  { id: '30', label: 'In 30 days', days: 30 },
  { id: '90', label: 'In 90 days', days: 90 },
  { id: '365', label: 'In a year', days: 365 },
] as const;
export type KeyExpiry = (typeof KEY_EXPIRY)[number]['id'];

/** The `expires_us` of a new key: null for Never. */
export function keyExpiresUs(choice: KeyExpiry, nowUs: number): number | null {
  const days = KEY_EXPIRY.find((each) => each.id === choice)?.days ?? null;
  return days === null ? null : Math.floor(nowUs + days * 86_400e6);
}

/** What a New Key attempt asked for, and the keys that were already there when it was sent. */
export type KeyAttempt = {
  readonly userId: string;
  readonly name: string;
  readonly expiresUs: number | null;
  readonly grants: readonly PutGrant[];
  /**
   * The IDs of the person's keys as the server listed them just before it was sent (`GET /keys`):
   * none of them can be what it made.
   */
  readonly before: ReadonlySet<string>;
  /** The server's time when it was sent, and when its last answer came back (null while one is still out). */
  readonly sinceUs: number;
  readonly untilUs: number | null;
};

/**
 * How far the server's clock as this browser estimates it may be behind the server's own: allowed only after the
 * attempt's last answer. Before it is sent, the server's own list (`before`) tells new from old, so no slack is given
 * there.
 */
const CLOCK_SLACK_US = 10e6;

/** The keys a lost answer may have made: none, exactly one (it can be revoked), or several no one can tell apart. */
type KeyCandidates =
  | { readonly kind: 'none' }
  | { readonly kind: 'one'; readonly key: Held<PrincipalToken> }
  | { readonly kind: 'alike'; readonly keys: readonly Held<PrincipalToken>[] };

const grantSet = (grants: readonly (Grant | PutGrant)[] | null | undefined) => (grants ?? [])
  .filter((grant) => grant.live || grant.playback).map((grant) => `${grant.camera_id}:${grant.live ? 1 : 0}${grant.playback ? 1 : 0}${grant.sound ? 1 : 0}`).sort().join(',');

/**
 * The keys a lost New Key answer may have made: absent from the server's
 * list read just before it was sent, for the same person, with the same name, expiry and cameras (the server keeps them
 * as sent), and made inside the attempt's window. A key that was there before is never one, however alike.
 */
export function keyCandidates(keys: Iterable<Held<PrincipalToken>>, attempt: KeyAttempt): KeyCandidates {
  const name = attempt.name.trim();
  const wanted = grantSet(attempt.grants);
  const found = [...keys].filter((key) => !attempt.before.has(key.id) && key.value.user_id === attempt.userId
    && key.value.name === name && (key.value.expires_us ?? null) === attempt.expiresUs && grantSet(key.value.grants) === wanted
    && key.value.created_us >= attempt.sinceUs
    && (attempt.untilUs === null || key.value.created_us <= attempt.untilUs + CLOCK_SLACK_US))
    .sort((a, b) => a.value.created_us - b.value.created_us || (a.id < b.id ? -1 : 1));
  if (!found.length) return { kind: 'none' };
  if (found.length === 1) return { kind: 'one', key: found[0] };
  return { kind: 'alike', keys: found };
}

/** When a key was made, to the second, in the server's time zone (UTC when it isn't known): "16 Dec at 14:32:05". */
export function madeAt(us: number, timeZone: string | undefined): string {
  const zone = zoneOrUtc(timeZone);
  const day = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', timeZone: zone }).format(us / 1000);
  return `${day} at ${formatTime(us, zone, true)}`;
}

/** A key's expiry for the lost-key list: "never expires" or "expires 15 Jan". */
export function expiresWords(expiresUs: number | null | undefined, nowUs: number, timeZone: string | undefined): string {
  return expiresUs === null || expiresUs === undefined ? 'never expires' : `expires ${shortDate(expiresUs, nowUs, timeZone)}`;
}

// --- An unresolved secret-issuing action ---------------------------------------------------------------------------

type Failure = Exclude<Result<unknown>, { ok: true }>;

/**
 * A bare 409 `conflict` to a same-key replay of a pairing or New Key: the API defines no "still
 * running" answer for these, so it leaves the invocation unresolved (Check Again), never pending or refused.
 * `already_issued` and `idempotency_mismatch` settle as before.
 */
export function bareConflict(failure: Failure): boolean {
  return failure.kind === 'api' && failure.status === 409 && failure.error.code === 'conflict';
}

/**
 * How long after its first send an unresolved invocation may still be asked about with its key:
 * the API keeps a key's receipt for 24 hours, less an hour's margin. After that a repeat could be taken as new.
 */
export const RECEIPT_CHECK_MS = 23 * 3_600_000;

/** Whether Check Again may still ask about an invocation first sent at `sentMs` (this browser's clock). */
export function receiptOpen(sentMs: number, nowMs: number): boolean {
  return nowMs - sentMs < RECEIPT_CHECK_MS;
}

// --- Signing in a new device -------------------------------------------------------------------------------------

/** What the Sign In a New Device sheet shows after asking for an invitation. */
export type PairingView =
  | { readonly kind: 'issuing' }
  /** The invitation: its QR code, its code and its time left. */
  | { readonly kind: 'shown'; readonly invitation: Invitation }
  /** Its five minutes passed: Make Another. */
  | { readonly kind: 'expired' }
  /**
   * The server said it made it already (`already_issued` to a repeat with the same key): the invitation exists, but its
   * code can't be shown again. Make Another asks for a new one with a new key.
   */
  | { readonly kind: 'lost' }
  /**
   * Not known whether it was made: no answer even after asking again with the same key, or a "try later" answer to
   * that repeat. Check Again resumes `invocation`, with its key (after `retryAfterMs`); only Make
   * Another uses a new one.
   */
  | { readonly kind: 'unresolved'; readonly invocation: Invocation; readonly retryAfterMs: number | null }
  /** Unresolved past `RECEIPT_CHECK_MS`: it can't be asked about any more, so only Make Another, after asking. */
  | { readonly kind: 'too-late' }
  /** The server said no, or isn't answering: a line, and Try Again. */
  | { readonly kind: 'failed'; readonly text: string }
  /** The page closed or this person's access changed: nothing to show. */
  | { readonly kind: 'stopped' };

export const PAIRING_LOST = 'The code was made, but its answer didn’t arrive, so it can’t be shown. It stops working within five minutes.';
export const PAIRING_UNRESOLVED = 'The server didn’t answer, so it isn’t known whether the code was made. Check Again asks about the same one.';
/** Said beside Make Another while the earlier attempt is unresolved. */
export const PAIRING_ANOTHER = 'Make Another makes a new code. The earlier one may already exist; it stops working within five minutes.';
export const PAIRING_TOO_LATE = 'It can no longer be checked whether the code was made. Any code from then has stopped working; Make Another makes a new one.';
/** The confirmation before a new code while an earlier one may exist. */
export const pairingAnotherTitle = (name: string) => `Make another code for ${name}?`;
export const PAIRING_ANOTHER_CONFIRM = 'The earlier code may already exist.';
export const PAIRING_EXPIRED = 'This code has expired.';

/** The sheet's state from the outcome of `issue` (engine.ts), with any Retry-After it carries. */
export function pairingView(outcome: ActionOutcome<Invitation>): PairingView {
  switch (outcome.kind) {
    case 'done':
    case 'exists':
      return { kind: 'shown', invitation: outcome.value };
    case 'already-issued':
      return { kind: 'lost' };
    case 'pending':
      return { kind: 'unresolved', invocation: outcome.invocation, retryAfterMs: null };
    case 'unclear':
      return outcome.invocation ? { kind: 'unresolved', invocation: outcome.invocation, retryAfterMs: outcome.retryAfterMs ?? null } : { kind: 'lost' };
    case 'offline':
      return { kind: 'failed', text: `${NOT_ANSWERING} ${NOT_ANSWERING_DETAIL}` };
    case 'forbidden':
      return { kind: 'failed', text: 'This server didn’t allow it. Checking your access…' };
    case 'gone':
      return { kind: 'failed', text: 'That person isn’t on this server any more.' };
    case 'refused':
      return { kind: 'failed', text: actionLine(outcome, () => '')?.text ?? 'The server didn’t accept this.' };
    case 'stopped':
      return { kind: 'stopped' };
  }
}

export const KEY_LOST = 'The key was made, but its answer didn’t arrive, so its secret can’t be shown. Revoke it and make another.';
export const KEY_UNRESOLVED = 'The server didn’t answer, so it isn’t known whether the key was made. Check Again asks about the same one.';
/** Said beside Make Another while the earlier attempt is unresolved. */
export const KEY_ANOTHER = 'Make Another makes a new key. The earlier one may already exist; check Integration keys and revoke it if you don’t need it.';
export const KEY_TOO_LATE = 'It can no longer be checked whether the key was made. Check Integration keys: if a key like it is there, revoke it if you don’t need it.';
/** The confirmation before a new key while an earlier one may exist. */
export const KEY_ANOTHER_TITLE = 'Make another key?';
export const KEY_ANOTHER_CONFIRM = 'The earlier key may already exist. If it does, check Integration keys and revoke the one you don’t need.';
/** The key baseline couldn't be read before sending. */
export const KEY_BASELINE_FAILED = 'Couldn’t read this person’s keys from the server, so the key wasn’t made. Try again.';
/** Revoke confirmed, but the key shown is no longer the only one the attempt may have made. */
export const KEY_ORPHAN_MOVED = 'Another key like it appeared, so they can’t be told apart. Nothing was revoked.';

// --- Saving a row ------------------------------------------------------------------------------------------------

/**
 * Saves one row's change through `writer` from a baseline taken now, telling the row its line as things happen:
 * "Saving…" after a second, "Couldn't confirm the change." as soon as that is so, what a later read found, and the
 * outcome's line (`lines.ts`). `changed` runs whenever what the writer shows may have moved. Nothing is sent before the
 * item is known.
 */
export async function saveRow<T>(writer: ItemWriter<T>, change: Change<T>, options: {
  readonly say: (value: T) => string;
  readonly line: (line: RowLine | null) => void;
  readonly changed: () => void;
  readonly words?: Readonly<Record<string, string>>;
  /** Where the edit started, when that was before now (a name field: when it gained focus). */
  readonly baseline?: Baseline<T>;
  /** The line a conflict leaves, when the row says it in its own words. */
  readonly conflict?: (outcome: Outcome<T>) => RowLine | null;
  readonly setting?: string;
}): Promise<Outcome<T> | null> {
  if (!writer.item) return null;
  options.line(null);
  const pending = writer.save(options.baseline ?? writer.begin(), change, (step) => {
    if (step.kind === 'saving') options.line({ tone: 'info', text: SAVING });
    else if (step.kind === 'unclear') options.line({ tone: 'bad', text: UNCONFIRMED });
    else options.line({ tone: 'bad', text: unclearText(step.observed, (item) => options.say(item.value)) });
    options.changed();
  }, options.setting);
  options.changed();
  const outcome = await pending;
  options.changed();
  // A refusal says what the row still shows; the other outcomes don't need it (and the item may be gone).
  if (outcome.kind === 'conflict' && options.conflict) options.line(options.conflict(outcome));
  else options.line(outcomeLine(outcome, { say: options.say, shown: writer.shown?.value as T, words: options.words }));
  return outcome;
}

/** The server's reasons in People's own words. */
export const PEOPLE_REFUSALS: Readonly<Record<string, string>> = {
  last_admin: 'Someone has to stay an admin of this server.',
  invalid_value: 'The server didn’t accept this. A name can’t be empty or longer than 256 characters.',
};
