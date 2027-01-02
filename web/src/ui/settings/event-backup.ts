// Settings → Backup in words: copies of events on another disk or a network drive. What each place says of itself, when it asks for attention, and the changes the page's controls make. Plain
// TypeScript, tested without a browser. (`backup.ts` is about the settings file.)
import type { BackupPlace, BackupPlaceStatus, BackupSettings } from '../../lib/sw/api';
import { dayWords } from '../house-mode';
import { formatTime } from '../timeline/timezone';
import type { Change } from './engine';
import { REASONS } from './lines';
import { LAST, lockLines, ONLINE, partialLines, storeWhy } from './online-store';
import type { Attention } from './sections';
import { bytesText } from './storage';

export const BACKUP_CAPABILITY = 'backup.v1';
/** The kind of a place that is a folder on another disk or a network drive. */
export const FOLDER = 'folder';

const HOUR_US = 3_600_000_000;
const DAY_US = 24 * HOUR_US;

export const NEVER_WAITS = 'Copying never holds up recording or detection.';
export const LEDE_START = 'Copies of your events, kept somewhere else. If the server’s computer is stolen or its disk fails, events that are only there are gone.';
export const LEDE = 'Copies of your events, kept somewhere else.';

// --- Words -----------------------------------------------------------------------------------------------------------

/** The moment and place a line speaks from. */
export type Now = { readonly nowUs: number; readonly zone: string };

const events = (n: number) => `${n.toLocaleString('en-GB')} ${n === 1 ? 'event' : 'events'}`;

/** "at 14:20", "yesterday at 14:20", "on 3 Dec at 14:20". */
export function momentWords(atUs: number, { nowUs, zone }: Now): string {
  const day = dayWords(atUs, nowUs, zone);
  const on = day === '' ? '' : day === 'yesterday' ? 'yesterday ' : `on ${day} `;
  return `${on}at ${formatTime(atUs, zone)}`;
}

/** The same after "since": "since 14:20", "since yesterday at 14:20", "since 3 Dec at 14:20". */
export const sinceMoment = (atUs: number, now: Now): string => `since ${momentWords(atUs, now).replace(/^(at|on) /, '')}`;

/** How long ago, roughly: "just now", "2 minutes ago", "3 hours ago"; a moment from a day on. */
export function agoWords(atUs: number, now: Now): string {
  const minutes = Math.floor((now.nowUs - atUs) / 60_000_000);
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${minutes} ${minutes === 1 ? 'minute' : 'minutes'} ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} ${hours === 1 ? 'hour' : 'hours'} ago`;
  return momentWords(atUs, now);
}

/** "within the hour", "in 5 hours", "in 2 days". */
function untilWords(atUs: number, { nowUs }: Now): string {
  const hours = Math.floor((atUs - nowUs) / HOUR_US);
  if (hours < 1) return 'within the hour';
  if (hours < 48) return `in ${hours} ${hours === 1 ? 'hour' : 'hours'}`;
  return `in ${Math.floor(hours / 24)} days`;
}

/** What waits: "158 events are waiting, 1.1 GB." */
function waitingWords(status: BackupPlaceStatus): string {
  const n = status.waiting_events;
  const size = status.waiting_bytes ? `, about ${bytesText(status.waiting_bytes)}` : '';
  return `${events(n)} ${n === 1 ? 'is' : 'are'} waiting${size}.`;
}

const PRIVACY = 'The computer doesn’t let the server use this disk. On it, open System Settings → Privacy & Security → Files & Folders, and turn on Removable Volumes or Network Volumes for Spywake Server.';

/** What the page knows about a place beside its status. */
export type About = {
  readonly linux?: boolean;
  /** What it is: a folder unless said. */
  readonly kind?: string;
  /** Nothing at all is chosen to be copied. */
  readonly nothing?: boolean;
};

/** Why a place isn't working, as a sentence. A reason this page doesn't know is the disk's or the storage's error. */
export function whyWords(status: BackupPlaceStatus, now: Now, { linux = false, kind }: About = {}): string {
  if (kind === ONLINE && status.error !== 'server_error') {
    return storeWhy({ error: status.error, detail: status.error_detail }) ?? 'The storage answered with an error.';
  }
  switch (status.error) {
    case 'not_connected':
      return `The disk isn’t connected, or the folder isn’t there${status.failing_since_us == null ? '' : `, ${sinceMoment(status.failing_since_us, now)}`}.`;
    case 'folder_gone': return 'The disk is there, but the server’s folder isn’t on it.';
    case 'not_allowed': return linux ? 'The computer doesn’t let the server use this folder.' : PRIVACY;
    case 'not_writable': return 'The server can’t write to this folder, or its disk is read-only.';
    case 'full': return 'The disk is full of other things. Make some room on it.';
    case 'not_answering': return linux
      ? 'The disk doesn’t answer.'
      : 'The disk doesn’t answer. If the server’s computer is asking whether Spywake Server may use it, allow that.';
    case 'same_drive': return 'This folder is on the same disk as the recordings or the server’s own data, so copies on it would be lost with them.';
    case 'server_error': return 'The server can’t read or write its own list of copies, so it can’t tell what is copied.';
    default: return 'The disk answered with an error.';
  }
}

/** The short mark beside a place's name. */
export function placeTag(status: BackupPlaceStatus | null): string | null {
  if (status?.state !== 'failing') return null;
  return status.error === 'not_connected' ? 'Not connected' : 'Not working';
}

export type PlaceLine = { readonly tone: 'good' | 'slow' | 'info'; readonly text: string };

/** Whether nothing at all is chosen to be copied. */
export const nothingChosen = (value: BackupSettings | null): boolean => value !== null && !value.classes.length && !value.left_objects && !value.motion;

/** A place's lines: how it is doing, then what else the owner has to know. */
/** Pause and Resume beside a place: nothing about it is forgotten, and what happened meanwhile is copied after. */
export const pauseChange = (paused: boolean): Change<BackupPlace> => ({ fields: ['enabled'], apply: (place) => ({ ...place, enabled: !paused }) });

export function placeLines(status: BackupPlaceStatus | null, now: Now, camera: (id: string) => string | null, about: About = {}): PlaceLine[] {
  if (!status) return [{ tone: 'info', text: 'Checking…' }];
  const lines: PlaceLine[] = [];
  const waits = status.waiting_events > 0;
  if (status.state === 'off') {
    lines.push({ tone: 'info', text: status.stored_events
      ? `Paused. ${status.stored_events === 1 ? '1 copy stays' : `${status.stored_events.toLocaleString('en-GB')} copies stay`} there until ${status.stored_events === 1 ? 'its' : 'their'} time is over.`
      : 'Paused.' });
  } else if (status.state === 'failing') {
    lines.push({ tone: 'slow', text: `${whyWords(status, now, about)}${waits ? ` ${waitingWords(status)}` : ' Nothing is waiting.'}` });
  } else if (status.state === 'checking') {
    lines.push({ tone: 'info', text: 'Checking…' });
  } else if (about.nothing) {
    lines.push({ tone: 'slow', text: 'Nothing is chosen under Events with, so no events are copied.' });
  } else if (waits && status.state === 'making_way') {
    lines.push({ tone: 'info', text: `${waitingWords(status)} Only new events are copied while somebody watches from away.` });
  } else if (waits) {
    const slow = status.state === 'behind';
    const last = slow && status.last_copy_us != null ? ` The last copy was ${momentWords(status.last_copy_us, now)}.` : '';
    lines.push({ tone: slow ? 'slow' : 'info', text: `${slow ? 'Behind.' : 'Copying.'} ${waitingWords(status)}${last}` });
  } else if (status.last_copy_us != null) {
    const from = status.last_camera_id ? camera(status.last_camera_id) : null;
    lines.push({ tone: 'good', text: `Up to date. Last copy: ${from ? `${from}, ` : ''}${agoWords(status.last_copy_us, now)}.` });
  } else {
    lines.push({ tone: 'good', text: 'Up to date. There was nothing to copy yet.' });
  }
  if (waits && status.oldest_lost_us != null && (status.state === 'failing' || status.oldest_lost_us - now.nowUs < DAY_US)) {
    lines.push({ tone: 'slow', text: `The footage of the oldest one waiting is deleted here ${untilWords(status.oldest_lost_us, now)}.` });
  }
  if (status.missed_events > 0) {
    const n = status.missed_events;
    const last = status.missed_last_us == null ? '' : n === 1 ? `, from ${momentWords(status.missed_last_us, now).replace(/^(at|on) /, '')}` : `, the newest from ${momentWords(status.missed_last_us, now).replace(/^(at|on) /, '')}`;
    lines.push({ tone: 'slow', text: `${events(n)} of the last 30 days ${n === 1 ? 'was' : 'were'} deleted here before ${n === 1 ? 'it' : 'they'} could be copied${last}.` });
  }
  if (status.cleared_early) {
    const from = status.oldest_copy_us == null ? '' : ` The oldest there is from ${momentWords(status.oldest_copy_us, now).replace(/^(at|on) /, '')}.`;
    lines.push({ tone: 'info', text: `The disk is full, so its oldest copies go before their time.${from}` });
  }
  if (about.kind === ONLINE) lines.push(...partialLines(status), ...lockLines(status));
  return lines;
}

// --- Attention -------------------------------------------------------------------------------------------------------

/** Since when the event that waits longest has waited; null when nothing waits, or the place is off. */
function stuckSince(status: BackupPlaceStatus): number | null {
  return status.state === 'off' ? null : (status.waiting_since_us ?? null);
}

/** An amber dot beside Backup once something has waited for an hour. */
export function backupAttention(places: readonly BackupPlaceStatus[] | undefined, nowUs: number): Attention {
  const stuck = (places ?? []).some((status) => {
    const since = stuckSince(status);
    return since !== null && nowUs - since > HOUR_US;
  });
  return { count: null, level: stuck ? 'amber' : 'none' };
}

/** The banner over the page once something has waited for a day; null before that. */
export function bannerWords(name: string, status: BackupPlaceStatus | null, now: Now, about: About = {}): { readonly lead: string; readonly text: string } | null {
  const since = status && stuckSince(status);
  if (!status || since == null || now.nowUs - since <= DAY_US) return null;
  const n = status.waiting_events;
  const lost = status.oldest_lost_us == null ? '.' : `, and the oldest will be deleted here ${untilWords(status.oldest_lost_us, now)}.`;
  return {
    lead: status.last_copy_us != null && status.last_copy_us > since
      ? `Some events have waited for “${name}” ${sinceMoment(since, now)}.`
      : `Nothing has reached “${name}” ${sinceMoment(since, now)}.`,
    text: `${status.state === 'failing' ? `${whyWords({ ...status, failing_since_us: null }, now, about)} ` : ''}${events(n)} ${n === 1 ? 'is' : 'are'} waiting${lost}`,
  };
}

// --- What is copied --------------------------------------------------------------------------------------------------

/** The chips: a class code, or one of the two other kinds of event. */
export const COPIED = [
  { key: '1', label: 'People' },
  { key: '2', label: 'Vehicles' },
  { key: '3', label: 'Animals' },
  { key: 'left_objects', label: 'Left objects' },
  { key: 'motion', label: 'Only motion' },
] as const;

export function copiedChips(value: BackupSettings): { readonly key: string; readonly label: string; readonly pressed: boolean }[] {
  return COPIED.map(({ key, label }) => ({
    key, label, pressed: key === 'left_objects' || key === 'motion' ? value[key] : value.classes.includes(Number(key)),
  }));
}

/** Pressing a chip, from what it shows now. */
export function chipChange(key: string, on: boolean): Change<BackupSettings> {
  if (key === 'left_objects' || key === 'motion') return { fields: [key], apply: (value) => ({ ...value, [key]: on }) };
  const code = Number(key);
  return {
    fields: ['classes'],
    apply: (value) => ({ ...value, classes: [...value.classes.filter((each) => each !== code), ...(on ? [code] : [])].sort((a, b) => a - b) }),
  };
}

export const camerasChange = (cameras: readonly string[]): Change<BackupSettings> => ({
  fields: ['cameras'], apply: (value) => ({ ...value, cameras: [...cameras] }),
});

/** Whether copies have the cameras' sound: unless somebody said no. */
export const copiesSound = (value: BackupSettings): boolean => value.sound !== false;
export const copySoundChange = (on: boolean): Change<BackupSettings> => ({ fields: ['sound'], apply: (value) => ({ ...value, sound: on }) });

/** "people, vehicles and animals", as the page says a value back after a change made elsewhere. */
export function sayCopied(value: BackupSettings): string {
  const names = copiedChips(value).filter((chip) => chip.pressed).map((chip) => chip.label.toLowerCase());
  const what = names.length ? names.join(', ').replace(/, ([^,]*)$/, ' and $1') : 'nothing';
  return value.cameras.length ? `${what} from ${value.cameras.length} ${value.cameras.length === 1 ? 'camera' : 'cameras'}` : what;
}

// --- Places ----------------------------------------------------------------------------------------------------------

export const KEEP_DAYS = [7, 30, 60, 90, 180, 365] as const;
export const DEFAULT_KEEP_DAYS = 90;
/** The longest a folder may keep copies. */
export const MAX_KEEP_DAYS = 3650;

export const keepWords = (days: number): string => `${days.toLocaleString('en-GB')} ${days === 1 ? 'day' : 'days'}`;
/** The choices for Keep copies for, with the one it has when that is another. */
export const keepChoices = (days: number): number[] => [...new Set([...KEEP_DAYS, days])].sort((a, b) => a - b);
export const keepChange = (days: number): Change<BackupPlace> => ({
  fields: ['settings.keep_days'], apply: (value) => ({ ...value, settings: { ...value.settings, keep_days: days } }),
});

/** What a place at `directory` could be called: the disk's name on a Mac, otherwise the folder's. */
export function suggestedName(directory: string): string {
  const parts = directory.trim().split('/').filter(Boolean);
  return (parts[0] === 'Volumes' ? parts[1] : parts.at(-1)) ?? '';
}

/** A folder's refusal in this page's words; null for one it doesn't know. */
export const PLACE_REASONS: Readonly<Record<string, string>> = {
  folder_taken: 'Copies already go to this folder, or to one inside it.',
  folder_no_access: `The server isn’t allowed to open this folder. ${PRIVACY.replace(/^[^.]*\. /, 'If the server runs on a Mac: ')}`,
  drive_full: 'The disk is full.',
  folder_missing: 'There’s no folder at this path on the server’s computer. Connect the disk or the network drive there first.',
  volume_not_mounted: 'The disk this folder belongs on isn’t connected.',
  endpoint_invalid: 'This isn’t the address of an S3 store. It looks like s3.us-west-004.backblazeb2.com.',
  bucket_invalid: 'This isn’t a bucket’s name. It has only letters, digits, hyphens and dots.',
  bucket_taken: 'Copies already go to this bucket.',
  key_id_invalid: 'Enter the ID of the key.',
  secret_missing: 'Enter the key itself too: the server keeps it only for the same address and key ID.',
  key_mistyped: `These aren’t the last ${LAST} letters of the key.`,
  full_sign_in_required: 'Sign in with your name and password first, then try again.',
  markers_missing: 'The copies made so far aren’t in this folder. Add it as another place instead.',
};
export function placeRefusal(refused: { readonly reason?: string; readonly message: string }): string {
  const known = refused.reason ? (PLACE_REASONS[refused.reason] ?? REASONS[refused.reason]) : undefined;
  return known ?? `The server didn’t accept this: ${refused.message.replace(/\.$/, '')}.`;
}
