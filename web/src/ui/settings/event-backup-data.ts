// Where Settings → Backup gets its data: the settings and the places from the admin mirror (kinds `backup` and
// `backup_place`), how each place is doing from the `/status` feed Storage reads too, and the writes.
import { derived, type Readable } from 'svelte/store';
import type { BackupPlace, BackupSettings } from '../../lib/sw/api';
import { versionTag, type Control, type Result } from '../../lib/sw/control';
import type { MirrorState } from '../../lib/sw/mirror';
import { itemsIn } from '../mirror-items';
import type { SessionStore } from '../session';
import type { Item, ReplaceAdapter } from './engine';
import { BACKUP_CAPABILITY, backupAttention } from './event-backup';
import { pathField } from './fields';
import { NO_ATTENTION, type Attention } from './sections';
import { statusFeedFor } from './storage-data';

/** The server looks at a folder for up to 20 seconds before it answers: a disk can be asleep. */
export const LOOK_MS = 30_000;

const PAGE = '/settings/backup';

export type HeldPlace = { readonly id: string; readonly item: Item<BackupPlace> };

/** The places, by name. */
export function backupPlaces(state: MirrorState | null): HeldPlace[] {
  return [...itemsIn(state, 'backup_place')].map(([id, item]) => ({ id, item }))
    .sort((a, b) => a.item.value.name.localeCompare(b.item.value.name, 'en-GB') || a.id.localeCompare(b.id));
}

const itemOf = <T>(result: Result<{ readonly version: number; readonly value: T }>): Result<Item<T>> =>
  result.ok ? { ...result, value: { version: result.value.version, value: result.value.value } } : result;

export function settingsAdapter(client: Control, mirrored: () => Item<BackupSettings> | null): ReplaceAdapter<BackupSettings> {
  return {
    target: { key: 'backup', href: PAGE, setting: 'What is copied' },
    read: async (signal) => itemOf(await client.backup(signal)),
    write: async (value, version, signal) => itemOf(await client.putBackup(value, versionTag(version), signal)),
    fields: pathField,
    mirrored,
  };
}

export function placeAdapter(client: Control, id: string, mirrored: () => Item<BackupPlace> | null): ReplaceAdapter<BackupPlace> {
  return {
    target: { key: `backup-place/${id}`, href: PAGE, setting: 'Place for copies', name: mirrored()?.value.name },
    read: async (signal) => itemOf(await client.backupPlace(id, signal)),
    write: async (value, version, signal) => itemOf(await client.putBackupPlace(id, value, { match: versionTag(version) }, signal)),
    remove: (version, signal) => client.deleteBackupPlace(id, versionTag(version), signal),
    fields: pathField,
    mirrored,
  };
}

/** Backup's dot in the sidebar. */
export function backupAttentionFor(session: SessionStore): Readable<Attention> {
  return derived([session.recorder, statusFeedFor(session)], ([recorder, feed]) =>
    (recorder?.info.capabilities.includes(BACKUP_CAPABILITY) ? backupAttention(feed.status?.backup?.places, session.serverNowUs()) : NO_ATTENTION));
}
