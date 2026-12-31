// Settings → Backup, online storage in words: the
// companies and their steps, what trying a store out showed, why one isn't working, and the backup key. Plain
// TypeScript, tested without a browser.
import type { BackupPlace, BackupPlaceSettings, BackupPlaceStatus, BackupPlaceTest } from '../../lib/sw/api';
import type { Change } from './engine';

export const ONLINE_CAPABILITY = 'backup.online.v1';
/** The kind of a place that is a bucket in a store that speaks S3. */
export const ONLINE = 's3';
/** How long the server asks the store to lock each copy. */
const LOCK_DAYS = 30;
const MBIT = 1_000_000;

// --- Companies -------------------------------------------------------------------------------------------------------

export type Company = {
  readonly id: 'b2' | 'r2' | 'other';
  readonly label: string;
  /** What the place is called until somebody renames it. */
  readonly name: string;
  readonly address: string;
  /** What the company calls the two halves of a key. */
  readonly keyId: string;
  readonly key: string;
  /** What to do at the company, in order; `code` spans between backticks. */
  readonly steps: readonly string[];
  /** A key that can't delete, where the company's own page can't make one, and the command that does. */
  readonly safer?: { readonly text: string; readonly command: string };
};

export const COMPANIES: readonly Company[] = [
  {
    id: 'b2', label: 'Backblaze B2', name: 'Backblaze', address: 's3.us-west-004.backblazeb2.com', keyId: 'keyID', key: 'applicationKey',
    steps: [
      'Sign in at backblaze.com, open Buckets under B2 Cloud Storage, and choose Create a Bucket. Keep it private, and set Object Lock to Enable. Use the bucket for nothing else.',
      'For a bucket you already have, click “Object Lock: Disabled” under Buckets and enable it, leaving the number of days empty.',
      'Leave its default retention unset: the server locks each copy for 30 days itself, in the way your own account can still undo.',
      'Open the bucket’s Lifecycle Settings and choose custom rules. File path: `events/`. Days till hide: 90. Days till delete: 1.',
      'Open Application Keys and choose Add a New Application Key, for this bucket only, with Read and Write.',
      'Copy the bucket’s Endpoint, its name, the keyID and the applicationKey into this form. The applicationKey is shown once.',
    ],
    safer: {
      text: 'That key can also delete copies and undo their lock. For one that can’t, use Backblaze’s own `b2` program, signed in with your master key. `uvx` runs it without installing. Put in your bucket’s name:',
      command: 'uvx --from b2 b2 key create --bucket my-bucket cameras listFiles,readFiles,writeFiles,readFileRetentions,writeFileRetentions,readBucketLifecycleRules',
    },
  },
  {
    id: 'r2', label: 'Cloudflare R2', name: 'Cloudflare R2', address: 'account-id.r2.cloudflarestorage.com', keyId: 'Access Key ID', key: 'Secret Access Key',
    steps: [
      'Sign in at dash.cloudflare.com, open R2 and choose Create bucket. Use it for nothing else.',
      'In its Settings, add a bucket lock rule: prefix `events/`, 30 days. R2 locks copies only this way.',
      'There too, add an object lifecycle rule: prefix `events/`, delete after 90 days.',
      'Back in R2, open Manage API tokens and make one with Object Read & Write, for this bucket only.',
      'Copy the S3 address it shows, the bucket’s name, the Access Key ID and the Secret Access Key into this form. They are shown once.',
    ],
  },
  {
    id: 'other', label: 'Another S3 store', name: 'Online storage', address: 's3.example.com', keyId: 'Access key ID', key: 'Secret access key',
    steps: [
      'Make a bucket used for nothing else, with object lock on. Many stores can turn it on only while the bucket is being made.',
      'Add a lifecycle rule that deletes what is under `events/` after 90 days.',
      'Make a key for this bucket only, that can add files, read them and lock them, but not delete them or lift a lock.',
      'Copy the store’s address, the bucket’s name and the key into this form.',
    ],
  },
];
export const companyOf = (id: string): Company => COMPANIES.find((company) => company.id === id) ?? COMPANIES[2];

/** An address as a person reads it, without its `https://`. */
export const bareAddress = (endpoint: string | null | undefined): string => (endpoint ?? '').replace(/^https:\/\//, '');

/** The company an address belongs to, for the names of its key. */
export function companyAt(endpoint: string | null | undefined): Company {
  const host = bareAddress(endpoint);
  return companyOf(/\.backblazeb2\.com$/.test(host) ? 'b2' : /\.r2\.cloudflarestorage\.com$/.test(host) ? 'r2' : 'other');
}

// --- How it is doing -------------------------------------------------------------------------------------------------

type Said = { readonly error?: string | null; readonly detail?: string | null };

/** Why online storage isn't working, as a sentence; null for a reason that isn't its own. */
export function storeWhy({ error, detail }: Said): string | null {
  switch (error) {
    case 'auth': return 'The storage refused the key. It may be mistyped, deleted, or made for another bucket.';
    case 'not_found': return 'The storage has no bucket with this name.';
    case 'connect': return 'The server can’t reach the storage. Check its address, and the server’s internet connection.';
    case 'timeout': return 'The storage doesn’t answer.';
    case 'tls': return 'The server can’t make a secure connection to this address.';
    case 'clock': return 'The storage refused this because the time on the server’s computer is wrong. Set it to be kept automatically.';
    case 'busy': return 'The storage is busy and asked the server to come back later.';
    case 'full': return 'The storage takes no more. Its spending limit may be reached.';
    case 'refused': return `The storage refused a copy${detail ? ` (${detail})` : ''}.`;
    case 'needs_credential': return 'The server doesn’t have the key to this storage. Enter it again.';
    case 'needs_key': return 'There is no backup key yet, and nothing is sent without one.';
    default: return null;
  }
}

export type StoreLine = { readonly tone: 'good' | 'slow' | 'info'; readonly text: string };

/** Copies that have only part of their event; none when there are none. */
export function partialLines(status: BackupPlaceStatus): StoreLine[] {
  const n = status.partial_events ?? 0;
  return n ? [{ tone: 'slow', text: `Only part of ${n === 1 ? '1 event' : `${n.toLocaleString('en-GB')} events`} was kept there. The rest was deleted here before it could be copied.` }] : [];
}

/** What the page says about deleting copies, beside how the place is doing. */
export function lockLines(status: BackupPlaceStatus): StoreLine[] {
  const refusal = status.lock_refusal ? ` The storage said ${status.lock_refusal}.` : '';
  const loose = status.unlocked_events ?? 0;
  const some: StoreLine[] = loose && status.lock !== 'bucket' && status.lock !== 'none'
    ? [{ tone: 'slow', text: `${loose.toLocaleString('en-GB')} ${loose === 1 ? 'copy isn’t' : 'copies aren’t'} locked against deletion.${refusal}` }] : [];
  switch (status.lock) {
    case 'copies': return [
      status.can_lift_lock
        ? { tone: 'info', text: `Copies are locked for ${LOCK_DAYS} days, but the server’s key can undo that.` }
        : { tone: 'info', text: `Copies can’t be deleted for ${LOCK_DAYS} days.` }, ...some];
    case 'bucket': return [{ tone: 'info', text: status.can_lift_lock
      ? 'The bucket’s own rule keeps copies from being deleted, but the server’s key can undo that.'
      : 'The bucket’s own rule keeps copies from being deleted.' }];
    case 'unseen': return [{ tone: 'info', text: 'The storage accepted the lock on copies. The server’s key can’t show whether it holds.' }, ...some];
    case 'none': return [{ tone: 'slow', text: `Copies aren’t locked: whoever has the key can delete them, if it allows that.${refusal}` }];
    default: return some;
  }
}

// --- Trying it out ---------------------------------------------------------------------------------------------------

/** What trying a store out showed, line by line. */
export function testLines(test: BackupPlaceTest, company: Company): StoreLine[] {
  if (test.error || !test.can_add) return [{ tone: 'slow', text: storeWhy(test) ?? 'The storage answered with an error.' }];
  const lines: StoreLine[] = [test.can_read
    ? { tone: 'good', text: 'It can add and read.' }
    : { tone: 'slow', text: 'It can add, but this key can’t read. Getting copies back needs another key.' }];
  const locked = test.lock === 'copies' || test.lock === 'bucket';
  if (test.lock === 'copies') {
    lines.push(test.can_lift_lock
      ? { tone: 'slow', text: `Copies are locked for ${LOCK_DAYS} days, but this key can undo that. So could a thief who gets into the server’s computer.` }
      : { tone: 'good', text: `Copies are locked for ${LOCK_DAYS} days, and this key can’t undo that.` });
  } else if (test.lock === 'bucket') {
    lines.push(test.can_lift_lock
      ? { tone: 'slow', text: 'The bucket’s own rule keeps copies from being deleted, but this key can undo that. So could a thief who gets into the server’s computer.' }
      : { tone: 'good', text: 'The bucket’s own rule keeps copies from being deleted.' });
  } else if (test.lock === 'unseen') {
    lines.push({ tone: 'info', text: 'It accepted a lock on copies. This key can’t show whether it holds.' });
  } else {
    const how = company.id === 'r2' ? 'Add a bucket lock rule for `events/`.' : 'Turn on Object Lock for the bucket.';
    lines.push({ tone: 'slow', text: `Copies wouldn’t be locked. ${how}${test.lock_refusal ? ` The storage said ${test.lock_refusal}.` : ''}` });
  }
  if (!test.can_delete && !locked) {
    lines.push({ tone: 'good', text: 'This key can’t delete, so a thief with the server’s computer can’t either.' });
  } else if (test.can_delete) {
    lines.push(test.lock === 'none'
      ? { tone: 'slow', text: 'This key can delete, so a thief who gets into the server’s computer could delete every copy.' }
      : { tone: 'info', text: 'This key can delete a copy once its lock has ended.' });
  }
  lines.push(clearing(test.clears_copies));
  return lines;
}

/** Whether the bucket deletes old copies: the server never does. Nothing is claimed when the key may not look. */
function clearing(clears: boolean | null | undefined): StoreLine {
  if (clears) return { tone: 'good', text: 'A rule of the bucket deletes old copies.' };
  return clears === false
    ? { tone: 'slow', text: 'No rule of the bucket deletes old copies, so they stay there and cost money until you set one. Show me how has the step.' }
    : { tone: 'info', text: 'The bucket has to delete old copies itself. This key can’t show whether that is set.' };
}

/** "21 Mb/s". */
export const speedWords = (bps: number): string => `${bps < 10 * MBIT ? Number((bps / MBIT).toFixed(1)) : Math.round(bps / MBIT).toLocaleString('en-GB')} Mb/s`;

/** What uploads may use to begin with: half of what the line sent, so the rest of the house keeps the other half. */
export const startingLimit = (bps: number | null | undefined): number => (bps ? Math.max(1, Math.floor(bps / MBIT / 2)) * MBIT : 0);

// --- Changes ---------------------------------------------------------------------------------------------------------

export const LIMITS = [0, 1, 2, 5, 10, 20, 50, 100] as const;
export const MAX_LIMIT = 10_000;
export const limitOf = (settings: BackupPlaceSettings): number => (settings.upload_limit_bps ?? 0) / MBIT;
export const limitWords = (mbit: number): string => (mbit ? `${mbit.toLocaleString('en-GB', { maximumFractionDigits: 1 })} Mb/s` : 'No limit');
export const limitChoices = (mbit: number): number[] => [...new Set([...LIMITS, mbit])].sort((a, b) => a - b);

const settingChange = <K extends 'upload_limit_bps' | 'video'>(key: K, value: BackupPlaceSettings[K]): Change<BackupPlace> => ({
  fields: [`settings.${key}`], apply: (place) => ({ ...place, settings: { ...place.settings, [key]: value } }),
});
export const limitChange = (mbit: number): Change<BackupPlace> => settingChange('upload_limit_bps', Math.round(mbit * MBIT));
export const videoChange = (video: string): Change<BackupPlace> => settingChange('video', video === 'small' ? 'small' : 'full');
export const videoWords = (video: string | null | undefined): string => (video === 'small' ? 'Small video only' : 'Full quality');

/** A new place's settings from what was typed. The server puts the address in order. */
export function storeSettings(typed: { address: string; bucket: string; region: string; keyId: string }): BackupPlaceSettings {
  return {
    endpoint: typed.address.trim(), bucket: typed.bucket.trim(), access_key_id: typed.keyId.trim(),
    ...(typed.region.trim() ? { region: typed.region.trim() } : {}),
  };
}

/** Whether what the server has is the place that was sent: it puts the address in order and says it has the key. */
export const samePlace = (held: BackupPlace, sent: BackupPlace): boolean =>
  held.kind === sent.kind && held.name === sent.name && held.settings.bucket === sent.settings.bucket
  && held.settings.access_key_id === sent.settings.access_key_id;

// --- The backup key --------------------------------------------------------------------------------------------------

/** How many of its last letters the server wants to hear, to lock to the key that was shown and no other. */
export const LAST = 8;

/** The key as it is shown: its fixed beginning, then groups of four counted from the end, so its last letters are the last two. */
export function keyGroups(key: string): readonly string[] {
  const start = key.indexOf('-1') + 2;
  return start > 1 ? [key.slice(0, start), ...(key.slice(start).match(/.{1,4}(?=(?:.{4})*$)/g) ?? [])] : [key];
}

export const lastOf = (key: string): string => key.slice(-LAST);

export const KEY_FILE = 'Camera backup key.txt';
/** The file Save as a File makes: the key, and what to do with it on a day with no server. */
export const keyFile = (key: string, made: string): string => `Camera backup key, made ${made}

${key}

Only this key opens the online copies of your cameras' events. Nobody can give it to you again. Keep it away from the server's computer.

To open copies without the server: sign in to your online storage, download "Open a backup.html" and the files of the event you want, open "Open a backup.html" in a browser, and give it this key. It works without the internet.
`;
