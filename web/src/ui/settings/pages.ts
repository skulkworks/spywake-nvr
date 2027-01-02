// The Settings pages and what each section publishes to the sidebar: the registration point for the packages after
// A section's page is a component given its `section` and the address's segments after it
// (`rest`, for a sub-page such as a camera's); one that takes no sub-pages has `subpages` unset, and an address under
// it is "Nothing in Settings at this address". A section's attention is a store made from the session when the
// Settings screen opens and dropped when it closes (`attentionFor`): a count beside its name, and none, an amber dot or
// a red dot. It reads what the session already holds (the mirror), so it costs nothing while Settings is closed.
import type { Component } from 'svelte';
import { derived, type Readable } from 'svelte/store';
import type { SessionStore } from '../session';
import AccountPage from './AccountPage.svelte';
import BackupPage from './BackupPage.svelte';
import CamerasPage from './CamerasPage.svelte';
import { detectionAttentionFor } from './detection-attention';
import DetectionPage from './DetectionPage.svelte';
import DevicePage from './DevicePage.svelte';
import { backupAttentionFor } from './event-backup-data';
import { notificationsAttentionFor } from './notification-data';
import LinksPage from './LinksPage.svelte';
import NotificationsPage from './NotificationsPage.svelte';
import PeoplePage from './PeoplePage.svelte';
import { plusAccess, plusAttention } from './plus';
import PlusPage from './PlusPage.svelte';
import RecordingPage from './RecordingPage.svelte';
import ServerPage from './ServerPage.svelte';
import { NO_ATTENTION, type Attention, type Section, type SectionId } from './sections';
import { storageAttentionFor } from './storage-data';
import StoragePage from './StoragePage.svelte';
import ViewingPage from './ViewingPage.svelte';

export type SectionPageProps = {
  readonly section: Section;
  /** The segments of the address after the section's own. */
  readonly rest: readonly string[];
  /** A line for the top of the page: why Settings brought the person here. */
  readonly note?: string | null;
};

export type SectionPage = { readonly page: Component<SectionPageProps>; readonly subpages?: boolean };

export const PAGES: Readonly<Record<SectionId, SectionPage>> = {
  cameras: { page: CamerasPage, subpages: true },
  recording: { page: RecordingPage, subpages: true },
  detection: { page: DetectionPage, subpages: true },
  notifications: { page: NotificationsPage },
  viewing: { page: ViewingPage },
  storage: { page: StoragePage },
  backup: { page: BackupPage },
  people: { page: PeoplePage, subpages: true },
  links: { page: LinksPage },
  server: { page: ServerPage },
  plus: { page: PlusPage },
  device: { page: DevicePage },
  account: { page: AccountPage },
};

/** Each section's attention, made from the session; Storage's comes from /status. */
export const ATTENTION: Readonly<Partial<Record<SectionId, (session: SessionStore) => Readable<Attention>>>> = {
  // How many cameras this server has.
  cameras: (session) => derived(session.catalog, (catalog): Attention => (catalog ? { count: catalog.length, level: 'none' } : NO_ATTENTION)),
  // A red dot while the detector is Stopped, an amber one while it is Behind; nothing otherwise.
  detection: detectionAttentionFor,
  // An amber dot while a place notifications go is failing; no count.
  notifications: notificationsAttentionFor,
  // An amber dot while a location is away, a red one while the server says its storage failed, from /status.
  storage: storageAttentionFor,
  // An amber dot once something has waited for an hour, from the same /status.
  backup: backupAttentionFor,
  // An amber dot once the Spywake+ key has ended or another server uses it.
  plus: () => derived(plusAccess, plusAttention),
  // How many people can use this server.
  people: (session) => derived(session.people, (people): Attention => (people ? { count: people.users.size, level: 'none' } : NO_ATTENTION)),
};
