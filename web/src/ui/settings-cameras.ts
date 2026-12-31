// Settings → Cameras, as plain functions: what the Remove dialog says
// from a count, what a camera being removed says from its `removal` entry, the toasts, the error lines, and a row's
// state in words. The components (CameraStateControl, RemoveCamera, SettingsCameras) only draw these.
import type { CameraState, Health, Removal, RemovalCount } from '../lib/sw/api';
import type { Result } from '../lib/sw/control';
import { tileState } from './tile-state';
import { zonedParts } from './timeline/timezone';
import { capital } from './words';

/** How long a state change, a count or a removal waits for its answer before the page treats it as lost. */
const REQUEST_TIMEOUT_MS = 10_000;

/** Whether this person changes cameras (their state, their settings): admins do. */
export function camerasSettingsShown(recorder: { readonly session: { readonly role: string } } | null | undefined): boolean {
  return recorder?.session.role === 'admin';
}

export const CAMERAS_LEAD = 'Changes here apply on every device signed in to this server.';
export const NO_CAMERAS = 'No cameras yet.';
export const STATE_HELP: Readonly<Record<CameraState, string>> = {
  active: 'Shown in the grid. Records, detects events and notifies.',
  hidden: 'Not shown in the grid on any device. Still records, detects events and notifies, and opens from the camera list (C) and from Events.',
  disabled: 'Stops recording and detecting. Its past events stay in Events with their pictures, but its footage can’t be played until it’s active again. Footage and events still age out as usual.',
};
export const STATE_NAMES: Readonly<Record<CameraState, string>> = { active: 'Active', hidden: 'Hidden', disabled: 'Disabled' };

export const DISABLE_TEXT = 'It stops recording and detecting events until you make it active again. Its past events stay in Events, without playback.';
export const disableTitle = (name: string) => `Disable ${name}?`;

export const CHANGED_ELSEWHERE = 'This camera was changed somewhere else. Its current state is shown.';
export const CHANGE_UNCONFIRMED = 'Couldn’t confirm the change. Check the camera’s state.';
export const REMOVAL_UNCONFIRMED = 'Couldn’t confirm the removal. Check this camera’s row.';
export const refusedText = (message: string) => `The server didn’t make the change: ${message.replace(/\.$/, '')}.`;

export const REMOVE_LEAD = 'This takes the camera off every device now and deletes its footage and events. It can’t be undone.';
export const REMOVE_WAY_OUT = 'To keep its events and footage, disable it instead.';
export const COUNTING = 'Counting footage and events…';
export const COUNT_FAILED = 'The server couldn’t count this camera’s footage and events, so it can’t be removed now.';
export const COUNT_CHANGED = 'This camera was changed somewhere else. Here are the current numbers.';
const ITS_SETTINGS = 'Its zones, masks and settings';
export const removeTitle = (name: string) => `Remove ${name}?`;

export const REMOVING_LINE = 'Removed. Deleting its footage and events…';

/** A size as the design writes it: GB, with one decimal under 10 GB; MB under 1 GB. */
export function sizeText(bytes: number): string {
  const gb = bytes / 1e9;
  if (gb >= 9.95) return `${Math.round(gb).toLocaleString('en-GB')} GB`;
  if (gb >= 0.995) return `${trimmed(gb.toFixed(1))} GB`;
  return `${Math.max(1, Math.round(bytes / 1e6))} MB`;
}

const trimmed = (text: string) => text.replace(/\.0$/, '');
const count = (n: number) => n.toLocaleString('en-GB');

/** Hours of footage: whole hours from 10 up, one decimal below, "less than an hour" below 0.1; never minutes. */
export function hoursText(recordedUs: number): string {
  const hours = recordedUs / 3_600_000_000;
  if (hours < 0.1) return 'less than an hour';
  if (hours >= 9.95) return `${count(Math.round(hours))} hours`;
  const value = trimmed(hours.toFixed(1));
  return `${value} ${value === '1' ? 'hour' : 'hours'}`;
}

/** A date in the server's zone, "16 Nov", with the year when it is not this year. */
export function dateText(us: number, nowUs: number, timeZone: string): string {
  const p = zonedParts(us, timeZone);
  const year = zonedParts(nowUs, timeZone).year;
  return p.year === year ? `${p.day} ${p.monthShort}` : `${p.day} ${p.monthShort} ${p.year}`;
}

/** "16 Nov – 16 Dec", or one date when both fall on the same day. */
function spanText(firstUs: number, lastUs: number, nowUs: number, timeZone: string): { text: string; oneDay: boolean } {
  const first = dateText(firstUs, nowUs, timeZone);
  const last = dateText(lastUs, nowUs, timeZone);
  return first === last ? { text: first, oneDay: true } : { text: `${first} – ${last}`, oneDay: false };
}

/** One line of what a removal will delete, with its kind for the page's tests. */
type CountLine = { readonly kind: 'footage' | 'events' | 'settings' | 'rules' | 'changed' | 'quarantine' | 'lower-bound'; readonly text: string };

/** The Remove dialog's lines from a count: what will be lost, then why any part is only a lower bound. */
/**
 * Whether the Remove dialog's figures are out of date: they were counted at one camera version and the mirror now
 * has another. A version not known yet when the count was asked is out of date as soon as one is.
 */
export function countOutOfDate(countedAt: number | undefined, live: number | undefined): boolean {
  return live !== undefined && countedAt !== live;
}

export function countLines(removal: RemovalCount, nowUs: number, timeZone: string): CountLine[] {
  const lines: CountLine[] = [];
  const { footage, events, rules } = removal;
  if (footage.recorded_us > 0 && footage.first_us != null && footage.last_us != null) {
    const span = spanText(footage.first_us, footage.last_us, nowUs, timeZone);
    const text = `${hoursText(footage.recorded_us)} of footage, ${span.oneDay ? `on ${span.text}` : span.text} (${sizeText(footage.bytes)})`;
    lines.push({ kind: 'footage', text: footage.at_least ? `At least ${text}` : capital(text) });
  } else {
    lines.push({ kind: 'footage', text: footage.at_least ? 'No footage counted' : 'No footage' });
  }
  if (!events.at_least || events.count != null) {
    const n = events.count ?? 0;
    let text: string;
    if (n === 0 || events.first_us == null || events.last_us == null) text = 'No events';
    else if (n === 1) text = `1 event on ${dateText(events.first_us, nowUs, timeZone)}, with its pictures`;
    else text = `${count(n)} events, ${spanText(events.first_us, events.last_us, nowUs, timeZone).text}, with their pictures`;
    lines.push({ kind: 'events', text: events.at_least && n > 0 ? `At least ${text}` : text });
  }
  lines.push({ kind: 'settings', text: ITS_SETTINGS });
  if (rules.turned_off.length === 1) {
    lines.push({ kind: 'rules', text: `The rule “${rules.turned_off[0].name}” watches only this camera and will be turned off` });
  } else if (rules.turned_off.length > 1) {
    lines.push({ kind: 'rules', text: `${rules.turned_off.length} rules watch only this camera and will be turned off` });
  }
  if (rules.changed.length === 1) lines.push({ kind: 'changed', text: `It’s taken out of the rule “${rules.changed[0].name}”` });
  else if (rules.changed.length > 1) lines.push({ kind: 'changed', text: `It’s taken out of ${rules.changed.length} other notification rules` });
  if (footage.quarantined === 1) lines.push({ kind: 'quarantine', text: '1 damaged file is kept in quarantine and isn’t deleted.' });
  else if (footage.quarantined > 1) lines.push({ kind: 'quarantine', text: `${count(footage.quarantined)} damaged files are kept in quarantine and aren’t deleted.` });
  for (const location of footage.locations) {
    if (location.reason === 'away') {
      lines.push({ kind: 'lower-bound', text: `Footage on “${location.name}” can’t be counted because the drive isn’t connected. It will be deleted when it’s back.` });
    } else if (location.reason === 'checking') {
      lines.push({ kind: 'lower-bound', text: `“${location.name}” is still being checked, so its footage may be more than counted. All of it will be deleted.` });
    }
  }
  if (events.at_least) lines.push({ kind: 'lower-bound', text: 'The events couldn’t be counted. All of them will be deleted.' });
  return lines;
}

/** The lines under a camera being removed, from its `removal` entry, so they read the same after a reload. */
export function progressLines(removal: Removal): string[] {
  const lines = [REMOVING_LINE];
  const { footage } = removal;
  if (footage.bytes_left > 0) {
    const size = sizeText(footage.bytes_left);
    lines.push(footage.at_least ? `At least ${size} of footage left to delete.` : `${size} of footage left to delete.`);
  }
  for (const location of footage.locations) {
    if (location.state === 'away') lines.push(`“${location.name}”: its footage will be deleted when the drive is connected.`);
    else if (location.state === 'checking') lines.push(`“${location.name}”: waiting for the server to finish checking it.`);
  }
  if (removal.pictures === 'waiting') lines.push('Its pictures will be deleted when the server can reach their folder.');
  if (footage.quarantined === 1) lines.push('1 damaged file is kept in quarantine. The server doesn’t delete it.');
  else if (footage.quarantined > 1) lines.push(`${count(footage.quarantined)} damaged files are kept in quarantine. The server doesn’t delete those.`);
  return lines;
}

/** The toast once a removal is answered: a location away is named, since its footage waits for the drive. */
export function removedToast(name: string, removal: Removal): string {
  const away = removal.footage.locations.find((location) => location.state === 'away');
  return away
    ? `${name} was removed. Footage on “${away.name}” will be deleted when that drive is connected.`
    : `${name} was removed. Its footage and events are being deleted.`;
}

/** A camera's state in words, as its tile says it: Live, Connecting, Offline and so on, and Off for a Disabled one. */
export function stateWords(state: CameraState, health: Health | undefined, now: number, timeZone: string): string {
  if (state === 'disabled') return 'Off';
  const tile = tileState({ health, now, timeZone });
  if (tile.tone === 'live') return 'Live';
  return tile.chip ?? 'No state yet';
}

/**
 * What a state change's answer means for the row: done; refused because the camera changed elsewhere (412); refused
 * for another reason (its message); forbidden (403: the session checks this person's access again,
 * and shows no line); or unconfirmed (no answer, or one this client cannot read: it may still apply).
 */
export type ChangeOutcome =
  | { readonly kind: 'done' }
  | { readonly kind: 'forbidden' }
  | { readonly kind: 'changed-elsewhere'; readonly line: string }
  | { readonly kind: 'refused'; readonly line: string }
  | { readonly kind: 'unconfirmed'; readonly line: string };

export function changeOutcome(result: Result<unknown>): ChangeOutcome {
  if (result.ok) return { kind: 'done' };
  if (result.kind === 'api' && result.status === 403) return { kind: 'forbidden' };
  if (result.kind === 'api' && result.status === 412) return { kind: 'changed-elsewhere', line: CHANGED_ELSEWHERE };
  if (result.kind === 'api') return { kind: 'refused', line: refusedText(result.error.message) };
  if (result.kind === 'protocol' && result.status !== undefined && result.status < 500) return { kind: 'refused', line: refusedText(result.message) };
  return { kind: 'unconfirmed', line: CHANGE_UNCONFIRMED };
}

/**
 * A removal's answer: removed, changed since the count (412: count again), refused, forbidden (403: access is checked
 * again), or no answer (sent once more with the same key).
 */
export type RemoveOutcome =
  | { readonly kind: 'removed'; readonly removal: Removal }
  | { readonly kind: 'forbidden' }
  | { readonly kind: 'changed' }
  | { readonly kind: 'refused'; readonly line: string }
  | { readonly kind: 'no-answer' };

export function removeOutcome(result: Result<{ readonly removal: Removal }>): RemoveOutcome {
  if (result.ok) return { kind: 'removed', removal: result.value.removal };
  if (result.kind === 'api' && result.status === 403) return { kind: 'forbidden' };
  if (result.kind === 'api' && result.status === 412) return { kind: 'changed' };
  if (result.kind === 'api') return { kind: 'refused', line: refusedText(result.error.message) };
  if (result.kind === 'protocol' && result.status !== undefined && result.status < 500) return { kind: 'refused', line: refusedText(result.message) };
  return { kind: 'no-answer' };
}

/**
 * What came of the Remove dialog: removed (with its toast), no answer twice, disabled instead (with the change's
 * outcome), or, for a removal sent before the dialog was dismissed, refused (with the server's reason).
 */
export type RemoveResult =
  | { readonly kind: 'removed'; readonly toast: string }
  | { readonly kind: 'unconfirmed' }
  | { readonly kind: 'disabled'; readonly outcome: ChangeOutcome }
  | { readonly kind: 'refused'; readonly line: string };

/** A signal that aborts after the request timeout, so a request with no answer ends as a network failure. */
export function timeoutSignal(ms = REQUEST_TIMEOUT_MS): AbortSignal {
  return AbortSignal.timeout(ms);
}

/**
 * What the page's own read of a camera (`GET /cameras/{id}`, after an answer that never came) says, for Settings to
 * show: the camera as it is now, with its state and version; gone (404: removed); or nothing
 * known, to ask again: a refusal for another reason, a 503, a network failure, a reply this client cannot read.
 */
type CameraRead =
  | { readonly kind: 'read'; readonly state: CameraState; readonly version: number }
  | { readonly kind: 'gone' }
  | { readonly kind: 'again' };

export function cameraRead(result: Result<{ readonly version: number; readonly value: { readonly state?: CameraState | null; readonly enabled?: boolean } }> | null): CameraRead {
  if (!result) return { kind: 'again' };
  if (result.ok) {
    const state = result.value.value.state ?? (result.value.value.enabled === false ? 'disabled' : 'active');
    return { kind: 'read', state, version: result.value.version };
  }
  if (result.kind === 'api' && result.status === 404) return { kind: 'gone' };
  return { kind: 'again' };
}

/**
 * The state a Settings row shows: the mirror's, unless the page has read the camera itself at a newer version than the
 * mirror has (the mirror held up after an answer that never came).
 */
export function rowState(mirror: { readonly state: CameraState; readonly version: number | undefined }, read: { readonly state: CameraState; readonly version: number } | undefined): CameraState {
  return read && (mirror.version === undefined || mirror.version < read.version) ? read.state : mirror.state;
}

/** What a state change needs from the API client. */
type StateChanger = {
  putCameraState(id: string, state: CameraState, match: string, signal?: AbortSignal): Promise<Result<unknown>>;
};

/**
 * Sets a camera's state against its version (`state` alone in the body, If-Match from the camera's mirror entry), and
 * says what the answer means for the row. With no version known yet, nothing is sent.
 */
export async function changeCameraState(client: StateChanger, id: string, state: CameraState, version: number | undefined): Promise<ChangeOutcome> {
  if (version === undefined) return { kind: 'refused', line: refusedText('this camera’s version isn’t known yet') };
  return changeOutcome(await client.putCameraState(id, state, `"${version}"`, timeoutSignal()));
}
