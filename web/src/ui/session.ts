// The one place that knows whether this browser is signed in. Plain TypeScript: no component, no DOM beyond the two
// events it listens to, so it can be tested without a browser. Every screen reads it through `useSession()`.
import { DEMO, DEMO_REASON, visitProblem } from './demo';
import { get, readable, writable, type Readable, type Subscriber, type Unsubscriber } from 'svelte/store';
import type { Entry, Footage, Health, Info, ModeState, Removal, Session, Talking, Track, Zone } from '../lib/sw/api';
import { actionKey, Control, FULL_SIGN_IN, type Result } from '../lib/sw/control';
import type { KnownResource, MirrorState } from '../lib/sw/mirror';
import { mirrorStores } from '../lib/sw/stores';
import { peopleFrom, type People } from './accounts';
import { cameraVersionsFrom, catalogFrom, footageFrom, healthFrom, removalsFrom, sameCatalog, talkingFrom, zonesFrom, type CatalogCamera } from './cameras';
import {
  ActivityBuckets,
  analysisAvailable,
  Arrivals,
  DayCounts,
  IncidentHistory,
  LiveIncidents,
  type ActivityFetcher,
  type Clock,
  type DayCountsFetcher,
  type IncidentFilter,
  type IncidentsPageFetcher,
} from './events';
import { realClock } from './grid-pictures';
import { serverNowUs as serverNowAt, serverOffsetUs } from './server-clock';
import { normalizeCode, type SignInProblem } from './sign-in';
import { PROBE_DEADLINE_MS, ReconnectBackoff } from '../lib/sw/retry';
import { mediaLinkOpen, watchMediaLink } from '../lib/sw/media-proxy';
import { OFFLINE_AFTER_MS } from './link-status';
import type { BoxSettings } from '../lib/sw/box-settings';
import { followBoxSettings } from './boxes';
import { deviceSettings, type DeviceSettings } from './device-settings';
import { viewingRules, type ViewingItem, type ViewingRules } from './viewing-rules';

export type SessionState =
  /** Reading `/session` and `/info` before any screen draws. */
  | { readonly phase: 'loading' }
  /**
   * The server could not be reached at start: `retrying` while a try is under way, else `retryAt`, when the next one
   * starts by itself (milliseconds since the epoch, for "Trying again in 4 s.").
   */
  | { readonly phase: 'unreachable'; readonly retrying: boolean; readonly retryAt: number | null }
  /** Not signed in: the sign-in screen. */
  | { readonly phase: 'signed-out' }
  /** Signed in, with what the recorder said about itself and about this browser's session. */
  | { readonly phase: 'signed-in'; readonly info: Info; readonly session: Session }
  /**
   * Signed out while using the application: the sheet over the screen. The mirror and every picture have been
   * dropped; `info` and `session` are the last ones read, kept only so the dimmed screen behind can keep its layout.
   */
  | { readonly phase: 'ended'; readonly info: Info; readonly session: Session };

/** What the recorder said about itself and about this browser's session: what a screen needs to draw. */
export type Recorder = { readonly info: Info; readonly session: Session };

/**
 * Whether the grants in `/session` are current after the mirror's latest reset. The server resets the mirror when a
 * person's grants change, so from the start of a reset (`reset`: the mirror's count of resets) until a read of
 * `/session` started after its new snapshot has succeeded for this sign-in, `ready` is false. `reset` is null while
 * no reset has happened since this sign-in's first snapshot.
 */
export type GrantsState = { readonly reset: number | null; readonly ready: boolean };
const GRANTS_CURRENT: GrantsState = { reset: null, ready: true };
/** A grants read that failed, or that a later read of `/session` superseded, is tried again after 250 ms doubling to 10 s. */
const GRANTS_RETRY_BASE_MS = 250;
const GRANTS_RETRY_CAP_MS = 10_000;

/**
 * The recorder's information and the session while signed in, and also while signed out with the sheet up, so the
 * screen behind keeps its layout; null in every other phase. Screens read this, not the phase.
 */
export function recorderOf(state: SessionState): Recorder | null {
  return state.phase === 'signed-in' || state.phase === 'ended' ? { info: state.info, session: state.session } : null;
}

/** The sign-in form shared by the sign-in screen and the sheet. `waitSeconds` counts down after a 429. */
export type SignInState = { readonly busy: boolean; readonly problem: SignInProblem | null; readonly waitSeconds: number };

/** The mirror as the session drives it: started once when signed in, stopped when that ends. */
export type SessionMirror = {
  start(): void;
  stop(): void;
  /** Tries again at once while the mirror waits to retry. */
  retryNow?(): void;
  readonly state: Readable<MirrorState>;
};

/**
 * Whether the event socket is down: from when it drops, or fails before it ever connected,
 * until it is connected again; with when the mirror next tries, while it waits, and `since`, when it went down (the
 * session's clock, milliseconds since the epoch), so the screens can tell a short drop from a server out of reach.
 * Absent counts as not known.
 */
/**
 * The event socket's state: `down` from the moment it drops, `since` when, `retryAt` when the mirror next
 * tries; `unreachable` once the server is known to be out of reach: `/info` gave no answer within
 * its deadline and no media socket is open. Down but reachable is "Reconnecting…"; unreachable is the banner.
 */
export type Connection = { readonly down: boolean; readonly retryAt: number | null; readonly since?: number | null; readonly unreachable?: boolean };
const CONNECTED: Connection = { down: false, retryAt: null, since: null, unreachable: false };

/**
 * Whether this person's access is known: `checking` from a mirror reset that threw its
 * entries away (permissions changed, a new generation, a restore) until a read of `/session` for its new snapshot has
 * succeeded, and from a 403 (`checkAccess`) until a read of `/session` started after it has succeeded for this sign-in;
 * `check-failed` when that read failed: still not known, and `checkAccess` tries again.
 */
export type Access = 'current' | 'checking' | 'check-failed';

/**
 * This sign-in's events data, present only while signed in and `/info` advertises `analysis.v1`.
 * Holds the sign-in's one `LiveIncidents` and factories for per-screen loaders built on it. Every
 * loader made through it is disposed when the sign-in ends or `analysis.v1` goes away, so no loader
 * of an old sign-in survives a new one.
 */
export type SessionEvents = {
  readonly live: LiveIncidents;
  history(options?: { readonly clock?: Clock; readonly fetchIncidents?: IncidentsPageFetcher }): IncidentHistory;
  dayCounts(options?: { readonly clock?: Clock; readonly fetchDayCounts?: DayCountsFetcher }): DayCounts;
  activityBuckets(options?: { readonly clock?: Clock; readonly fetchActivity?: ActivityFetcher }): ActivityBuckets;
  arrivals(filter?: IncidentFilter): Arrivals;
  /** Ties `thing` to this sign-in: disposed when it ends (at once if it already has), like the loaders above. */
  own<T extends { dispose(): void }>(thing: T): T;
};

type SignInOutcome = { readonly ok: true } | { readonly ok: false; readonly problem: SignInProblem | 'empty' };

export type SessionOptions = {
  /** The device name sent with a code. Called once per attempt. */
  deviceName: () => string;
  /** Drops every picture at once (the page's media worker). Called whenever the session ends. */
  dropPictures?: () => void;
  /**
   * Told every track the mirror shows (track ID → `stationary_since_us`, null while it is moving) whenever that set
   * changes, so the page's media worker holds the boxes of tracks that are not moving between samples, and knows a
   * track the server says is moving again from one whose entry left at its end; an empty set when the session ends.
   */
  stillTracks?: (tracks: ReadonlyMap<string, number | null>) => void;
  origin?: string;
  send?: typeof fetch;
  now?: () => number;
  /** Clock for event loaders (`LiveIncidents` and per-screen loaders). Defaults to the real clock. */
  clock?: Clock;
  /** Where `sw-media-signed-out` is raised. Defaults to `window`. */
  media?: EventTarget;
  /** Where `visibilitychange` is raised. Defaults to `document`. */
  visibility?: EventTarget & { readonly visibilityState: string };
  /** Where the browser's `online` event is raised: the server is tried again at once. Defaults to `window`. */
  network?: EventTarget;
  /**
   * Whether a media socket is open (the page's media worker reports it), and word when that changes: while one is, the
   * server is there, whatever `/info` did, and the banner follows it as it opens and closes.
   * Defaults to the page's media worker (`mediaLinkOpen`, `watchMediaLink`).
   */
  mediaLink?: { open(): boolean; watch(listener: () => void): () => void };
  /** Spreads the waits when the server is out of reach at start. Defaults to `Math.random`. */
  random?: () => number;
  /**
   * Makes the session's one mirror over its control client; `signedOut` is called when the mirror finds the session
   * gone. Defaults to the real mirror (`mirrorStores`).
   */
  mirror?: (client: Control, signedOut: () => void) => SessionMirror;
  /** This device's settings, for `boxSettings`. Defaults to this browser's (`deviceSettings`). */
  device?: Readable<DeviceSettings>;
  /**
   * Given the whole box settings (this device's, and the rules from `viewingRules`) when a sign-in starts and on every
   * change while it lasts, for the page's media worker: the subscription is made per sign-in
   * and ended with it.
   */
  boxSettings?: (settings: BoxSettings) => void;
};

/** `busy` while the demo is asked; `problem` is the sentence for the person. */
export type VisitState = { readonly busy: boolean; readonly problem: string | null };
const NO_VISIT: VisitState = { busy: false, problem: null };
const IDLE: SignInState = { busy: false, problem: null, waitSeconds: 0 };
/** The recorder's redemption limit is per minute; a 429 without a usable Retry-After waits that long. */
const DEFAULT_WAIT_SECONDS = 60;
const NO_HEALTH: ReadonlyMap<string, Health> = new Map();
const NO_ZONES: ReadonlyMap<string, Zone> = new Map();
const NO_TALKING: ReadonlyMap<string, Talking> = new Map();
const NO_REMOVALS: ReadonlyMap<string, Removal> = new Map();
const NO_GONE: ReadonlySet<string> = new Set();
const NO_VERSIONS: ReadonlyMap<string, number> = new Map();
const NO_STILL: ReadonlyMap<string, number | null> = new Map();
const UNSET = Symbol('unset');
/** What cameras and the detector report as they run, several times a second: `entries` isn't published for these alone. */
const LIVE_KINDS: ReadonlySet<string> = new Set(['health', 'footage', 'track', 'incident']);

/**
 * Whether `health`, as the session's health store gave it, is from the present sign-in's mirror: false until its
 * first snapshot, behind the sheet, and after signing in again until the new snapshot; true from then on, even when
 * no camera has health.
 */
export function healthArrived(health: ReadonlyMap<string, Health>): boolean {
  return health !== NO_HEALTH;
}

/** The same entries: the same IDs, each the same entry or one with the same data (as after a resnapshot). */
function sameEntries(a: ReadonlyMap<string, Entry> | undefined, b: ReadonlyMap<string, Entry> | undefined): boolean {
  if ((a?.size ?? 0) !== (b?.size ?? 0)) return false;
  for (const [id, entry] of a ?? []) {
    const other = b?.get(id);
    if (!other) return false;
    if (other !== entry && JSON.stringify(other.resource) !== JSON.stringify(entry.resource)) return false;
  }
  return true;
}

/** The mirror's Viewing item (one entry, keyed by the installation ID), or null when it has none. */
function viewingFrom(entries: ReadonlyMap<string, Entry> | undefined): ViewingItem | null {
  for (const entry of entries?.values() ?? []) {
    if (entry.resource.kind === 'viewing') return { version: entry.version, value: (entry.resource as KnownResource<'viewing'>).data };
  }
  return null;
}

/** The mirror's Home or Away (one entry, keyed by the installation ID), or null when it has none. */
function modeFrom(entries: ReadonlyMap<string, Entry> | undefined): ModeState | null {
  for (const entry of entries?.values() ?? []) {
    if (entry.resource.kind === 'mode') return (entry.resource as KnownResource<'mode'>).data;
  }
  return null;
}

/** The same IDs at the same versions: an item written again unchanged still has a new version for its next `If-Match`. */
function sameVersions(a: ReadonlyMap<string, Entry> | undefined, b: ReadonlyMap<string, Entry> | undefined): boolean {
  if ((a?.size ?? 0) !== (b?.size ?? 0)) return false;
  for (const [id, entry] of a ?? []) if (b?.get(id)?.version !== entry.version) return false;
  return true;
}

/** The mirror's track entries: track ID → `stationary_since_us`, null while the track is moving. */
function stillFrom(tracks: ReadonlyMap<string, Entry> | undefined): ReadonlyMap<string, number | null> {
  const still = new Map<string, number | null>();
  for (const [id, { resource }] of tracks ?? []) {
    if (resource.kind !== 'track') continue;
    still.set(id, (resource.data as Track).stationary_since_us ?? null);
  }
  return still.size ? still : NO_STILL;
}

function sameStill(a: ReadonlyMap<string, number | null>, b: ReadonlyMap<string, number | null>) {
  if (a.size !== b.size) return false;
  for (const [id, since] of a) if (!b.has(id) || b.get(id) !== since) return false;
  return true;
}

/** Whether two `/info` replies differ only in `now_us`: avoids rebuilding screens on every visibility clock refresh. */
function sameInfo(a: Info, b: Info): boolean {
  if (a === b) return true;
  return (
    a.id === b.id &&
    a.timezone === b.timezone &&
    a.build === b.build &&
    JSON.stringify(a.capabilities) === JSON.stringify(b.capabilities) &&
    JSON.stringify(a.classes) === JSON.stringify(b.classes) &&
    JSON.stringify(a.versions) === JSON.stringify(b.versions) &&
    JSON.stringify(a.limits) === JSON.stringify(b.limits) &&
    a.demo === b.demo
  );
}
/** A 401 from these is an answer about the request, not about this browser's session. */
const NOT_SESSION_PATHS = new Set(['/v0/visits', '/v0/pairings/redeem', '/v0/sign-in/local-ticket', '/v0/logout']);

type Signed = { info: Info; session: Session };
type Read = { kind: 'signed-in'; value: Signed } | { kind: 'signed-out' } | { kind: 'unreachable' };

function requestPath(input: RequestInfo | URL): string {
  const href = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  try {
    return new URL(href).pathname;
  } catch {
    return '';
  }
}

/** The reason in an error reply, if it has one. */
async function reasonIn(reply: Response): Promise<unknown> {
  try { return (await reply.json()).reason; } catch { return undefined; }
}

function problemFor(result: Exclude<Result<unknown>, { ok: true }>): SignInProblem {
  if (result.kind === 'network') return 'unreachable';
  if (result.kind !== 'api') return 'failed';
  if (result.status === 429 || result.code === 'rate_limited') return 'rate-limited';
  if (result.code === 'already_issued') return 'used';
  if (result.code === 'expired') return 'expired';
  if (result.status === 401) return 'wrong';
  return 'failed';
}

export class SessionStore implements Readable<SessionState> {
  /** The control client every screen uses. A 401 from any of its calls while signed in ends the session here. */
  readonly client: Control;
  /**
   * Whether to ask for an ordinary sign-in: the server refused something this session, opened from an app, may not do.
   * False again at every change of session.
   */
  readonly fullSignIn = writable(false);
  /** The sign-in form's state. */
  readonly form: Readable<SignInState>;
  /** Whether this is a demo server, which anybody may visit: it says so to whoever isn't signed in. */
  readonly demo = writable(false);
  /** A visit being begun, or why it wasn't. */
  readonly visit = writable<VisitState>(NO_VISIT);
  /**
   * What a screen calls to draw: `recorderOf` the current state. It sends a new value only when the information
   * or the session changes, so the session ending under the sheet does not redraw the screen behind.
   */
  readonly recorder: Readable<Recorder | null>;
  /**
   * The cameras in the catalog, in the catalog's order (`catalogOrder`), from the session's mirror. Null until the
   * mirror's first complete snapshot of this session, so "no cameras" is never said while it is still loading. While
   * the sheet is up it keeps the last catalog, so the screen behind keeps its tiles; the same user signing in again
   * from the sheet to the same installation keeps it until the new snapshot arrives, anyone else starts from null. Null whenever no one is signed in. A mirror reset never empties it: the
   * last consistent catalog stays until the next one is complete.
   */
  readonly catalog: Readable<readonly CatalogCamera[] | null>;
  /** Health by camera ID from the session's mirror, on the same rules as `catalog`, but empty while the sheet is up. */
  readonly health: Readable<ReadonlyMap<string, Health>>;
  /**
   * Footage entries by camera ID from the session's mirror (capability footage.mirror): what each camera has kept and
   * whether it is recording now. A camera with no entry has nothing kept and is not recording. Null until the mirror's
   * first complete snapshot of this sign-in, and whenever no one is signed in (behind the sheet too). Published only
   * when an entry's data changed, as health is.
   */
  readonly footage: Readable<ReadonlyMap<string, Footage> | null>;
  /**
   * Zones by zone ID from the session's mirror (names for event headlines, without a separate request).
   * Empty before the mirror's first complete snapshot and whenever no one is signed in.
   */
  readonly zones: Readable<ReadonlyMap<string, Zone>>;
  /** Who is talking through which camera now, by camera ID (capability camera.talk). Empty whenever no one is signed in. */
  readonly talking: Readable<ReadonlyMap<string, Talking>>;
  /**
   * The server's Viewing item from the mirror, for its editor. Null until it arrives and
   * whenever no one is signed in; kept behind the sheet. Screens read `viewingRules`, not this.
   */
  readonly viewing: Readable<ViewingItem | null>;
  /**
   * Home or Away, who switched last and whether this person may (capability modes.v1), from the mirror. On the same rules
   * as `viewing`: null until it arrives, and the last one known while the server is out of reach.
   */
  readonly mode: Readable<ModeState | null>;
  /** How events and boxes are shown here: from the Viewing item, the defaults until it arrives (`viewing-rules.ts`). */
  readonly viewingRules: Readable<ViewingRules>;
  /**
   * The removals under way (the admin-only `removal` entries), by camera ID: a camera
   * being removed has left the catalog but stays in Settings → Cameras, with its progress, until its entry goes. Empty
   * before the mirror's first complete snapshot, for a viewer, and whenever no one is signed in.
   */
  readonly removals: Readable<ReadonlyMap<string, Removal>>;
  /**
   * Each camera's version by ID (the admin-only `camera` entries): the If-Match of a state change or a removal. Empty
   * before the first complete snapshot, for a viewer, and whenever no one is signed in.
   */
  readonly cameraVersions: Readable<ReadonlyMap<string, number>>;
  /**
   * The cameras that left the catalog during this sign-in (removed, or no longer shared with this person), by ID: the
   * events browser leaves their rows out at once and asks its counts again, without waiting for a reload. A
   * camera back in the catalog leaves the set. Empty whenever no one is signed in.
   */
  readonly goneCameras: Readable<ReadonlySet<string>>;
  /**
   * This sign-in's `LiveIncidents` and factories for per-screen loaders built on it. Present only while signed in
   * and `/info` advertises `analysis.v1`; null without it, while signed out (behind the sheet too), or if `analysis.v1`
   * disappears on a refresh of `/info`. A new sign-in makes a new one and disposes the old one and every loader on it.
   */
  readonly events: Readable<SessionEvents | null>;
  /**
   * How many complete snapshots the mirror has taken in this sign-in after its first one (a reset, then a new
   * snapshot): footage may have changed unseen meanwhile, so a screen holding loaded coverage asks for it again when
   * this rises. 0 at each sign-in and while no one is signed in.
   */
  readonly resnapshots: Readable<number>;
  /**
   * The latest mirror reset and whether a grants read for it has succeeded (`GrantsState`). Requests that name
   * cameras by grant wait while it is not ready, so none names a camera this person may no longer play back.
   */
  readonly grants: Readable<GrantsState>;
  /** Whether the event socket is down, for Settings' banner (`Connection`). Not down while no one is signed in. */
  readonly connection: Readable<Connection>;
  /** Whether this person's access is being checked again (`Access`), for Settings (4.9). */
  readonly access: Readable<Access>;
  /**
   * The mirror's last consistent state (after a complete snapshot), for Settings pages that read kinds no other store
   * publishes (an admin's camera items, logins, presets, zones and masks, the camera order, notification rules and
   * channels). Published only when a kind outside `LIVE_KINDS` changed, so what those hold here may be old: read them
   * from their own stores. A kind nothing changed keeps its map, so a page can tell its own kind changed by identity.
   * Null before this sign-in's first complete snapshot and whenever no one is signed in, behind the sheet too.
   */
  readonly entries: Readable<MirrorState | null>;
  /**
   * People, devices and integration keys from the session's mirror (`accounts.ts`): every one for an admin, a viewer's
   * own devices otherwise. Null until the mirror's first complete snapshot of this sign-in and whenever no one is signed
   * in (behind the sheet too). A reset that throws the mirror's entries away (permissions changed) clears it until the
   * fresh snapshot. Published only when one of the three kinds changed.
   */
  readonly people: Readable<People | null>;

  private readonly state = writable<SessionState>({ phase: 'loading' });
  private readonly formState = writable<SignInState>(IDLE);
  private readonly cleanups = new Set<() => void>();
  private readonly now: () => number;
  private readonly mediaLink: { open(): boolean; watch(listener: () => void): () => void };
  /** The server's time minus this device's, in microseconds, from the last `/info` read (`server-clock.ts`). */
  private clockOffsetUs = 0;
  /** Advances whenever a session begins or ends, so a 401 from a call made before then is not mistaken for a new end. */
  private generation = 0;
  private reading = 0;
  /** Counts re-reads of /session, so an older answer never replaces a newer one. */
  private refreshing = 0;
  /** Once disposed the store changes no state, starts no request, sets no timer and runs no cleanup. */
  private disposed = false;
  /** The sign-out under way; a second call while it runs gets the same attempt and result. */
  private signingOut?: Promise<boolean>;
  /** A report that the session ended arrived during that sign-out; if the sign-out fails, the session ends with the sheet. */
  private endedWhileSigningOut = false;
  private waitUntil = 0;
  private waitTimer?: ReturnType<typeof setTimeout>;
  /** The start's next try while the server is out of reach, and how long it waits. */
  private startTimer?: ReturnType<typeof setTimeout>;
  private readonly startBackoff: ReconnectBackoff;
  /**
   * After a network failure only: the same code tried again is the same action and keeps its idempotency key.
   * A true private field, so nothing reaches the code by enumerating or serialising the store. Dropped on success,
   * on a different code, when the session ends and on dispose.
   */
  #retryKey?: { code: string; key: ReturnType<typeof actionKey> };
  private detach?: () => void;
  private readonly mirror: SessionMirror;
  private mirrorRunning = false;
  /** The store's own subscriptions (to the mirror and to its state), dropped on dispose. */
  private readonly unsubscribers: Unsubscriber[] = [];
  private readonly catalogState = writable<readonly CatalogCamera[] | null>(null);
  private readonly healthState = writable<ReadonlyMap<string, Health>>(NO_HEALTH);
  private readonly footageState = writable<ReadonlyMap<string, Footage> | null>(null);
  private readonly zonesState = writable<ReadonlyMap<string, Zone>>(NO_ZONES);
  private readonly talkingState = writable<ReadonlyMap<string, Talking>>(NO_TALKING);
  private readonly viewingState = writable<ViewingItem | null>(null);
  private readonly modeState = writable<ModeState | null>(null);
  /** Ends the box settings' subscription (`boxSettings`) of the present sign-in; null while no one is signed in. */
  private stopBoxSettings: (() => void) | null = null;
  private readonly removalsState = writable<ReadonlyMap<string, Removal>>(NO_REMOVALS);
  private readonly versionsState = writable<ReadonlyMap<string, number>>(NO_VERSIONS);
  private readonly goneState = writable<ReadonlySet<string>>(NO_GONE);
  private readonly eventsState = writable<SessionEvents | null>(null);
  private readonly resnapshotState = writable(0);
  private readonly grantsState = writable<GrantsState>(GRANTS_CURRENT);
  private readonly connectionState = writable<Connection>(CONNECTED);
  /** The pending first check that the server is there, 3 s after the socket dropped. */
  private cancelLinkProbe: (() => void) | null = null;
  /**
   * The check under way: the session's one `/info`, never two at once, its deadline counted from
   * when it was sent; aborted with its deadline when the socket comes back, at sign-out and at dispose. `decides`:
   * the outage check, sent 3 s after the drop or later; the drop's own check, at once, only looks for a 401.
   */
  private linkProbe: { readonly controller: AbortController; cancelDeadline: () => void; readonly decides: boolean } | null = null;
  /** The last finished outage check found no server (no answer, or none in time) while the socket is down. */
  private probeFailed = false;
  private readonly accessState = writable<Access>('current');
  private readonly entriesState = writable<MirrorState | null>(null);
  private readonly peopleState = writable<People | null>(null);
  /**
   * The event socket was lost, or failed to open, and no socket has opened since: down through every
   * retry, snapshot and connecting phase until one opens, whether or not one had opened before. The first connection
   * of a signed-in period is not being down.
   */
  private socketLost = false;
  /** The mirror's count of discards last seen while running; null until its first state of this signed-in period. */
  private seenDiscards: number | null = null;
  /** A reset threw the entries away, and no grants read has succeeded since. */
  private awaitingGrants = false;
  /** The latest grants read for that reset failed: `check-failed`, with Try Again, while it is tried again. */
  private grantsCheckFailed = false;
  /**
   * While a 403's access check is open: the count of `/session` reads started before it. Only a read started after
   * it (a higher run), and applied, settles it; an older answer never does. Null when no check is open.
   */
  private accessCheckFrom: number | null = null;
  /** The latest read of `/session` for the open access check failed. */
  private accessCheckFailed = false;
  /** Advances with each grants read started or abandoned, so only the latest read's answer counts. */
  private grantsRun = 0;
  private grantsFailures = 0;
  private cancelGrantsRetry: (() => void) | null = null;
  /**
   * The mirror's catalog and health entries last published from, by identity: the mirror keeps a kind's map when an
   * event leaves it alone, so an event of another kind, a duplicate or a phase change costs one comparison. Unset
   * (`undefined` is a real value: no entries of that kind) until a session's first complete snapshot.
   */
  private publishedCatalog: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  /** The `camera_order` entries the catalog was last ordered by (capability camera.order). */
  private publishedOrder: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedHealth: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedFootage: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedZones: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedTalking: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedViewing: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedMode: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedRemovals: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedVersions: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedTracks: ReadonlyMap<string, Entry> | undefined | typeof UNSET = UNSET;
  private publishedPeople: readonly (ReadonlyMap<string, Entry> | undefined)[] | typeof UNSET = UNSET;
  /** The last mirror state seen while running, so events turned on mid-sign-in seed from it immediately. */
  private lastMirror: MirrorState | null = null;
  /** The current sign-in's `LiveIncidents` bundle and its cleanup, null without `analysis.v1` or while signed out. */
  private activeEvents: { readonly handle: SessionEvents; readonly dispose: () => void } | null = null;
  private readonly clock: Clock;
  /** The not-moving tracks last given to `stillTracks`. */
  private still = NO_STILL;
  /** The mirror's count of resets at the last state published from, or null before this sign-in's first snapshot. */
  private publishedResets: number | null = null;

  constructor(private readonly options: SessionOptions) {
    this.now = options.now ?? Date.now;
    this.mediaLink = options.mediaLink ?? { open: mediaLinkOpen, watch: watchMediaLink };
    this.startBackoff = new ReconnectBackoff(options.random);
    this.clock = options.clock ?? realClock;
    const send = options.send ?? fetch.bind(globalThis);
    this.client = new Control(options.origin ?? location.origin, this.watch(send));
    this.form = { subscribe: this.formState.subscribe };
    this.catalog = { subscribe: this.catalogState.subscribe };
    this.health = { subscribe: this.healthState.subscribe };
    this.footage = { subscribe: this.footageState.subscribe };
    this.zones = { subscribe: this.zonesState.subscribe };
    this.talking = { subscribe: this.talkingState.subscribe };
    this.viewing = { subscribe: this.viewingState.subscribe };
    this.mode = { subscribe: this.modeState.subscribe };
    this.removals = { subscribe: this.removalsState.subscribe };
    this.cameraVersions = { subscribe: this.versionsState.subscribe };
    this.goneCameras = { subscribe: this.goneState.subscribe };
    this.events = { subscribe: this.eventsState.subscribe };
    this.resnapshots = { subscribe: this.resnapshotState.subscribe };
    this.grants = { subscribe: this.grantsState.subscribe };
    this.connection = { subscribe: this.connectionState.subscribe };
    this.access = { subscribe: this.accessState.subscribe };
    this.entries = { subscribe: this.entriesState.subscribe };
    this.people = { subscribe: this.peopleState.subscribe };
    this.mirror = (options.mirror ?? mirrorStores)(this.client, () => this.reportSignedOut());
    // The banner follows media opening and closing while the event socket is down.
    this.unsubscribers.push(this.mediaLink.watch(() => { if (!this.disposed) this.followReach(); }));
    // Only a consistent mirror is published: one with a cursor, after a complete snapshot. Its empty state while
    // stopped or resetting never reaches a screen. LiveIncidents also sees cursor-less states so it notices resets.
    this.unsubscribers.push(this.mirror.state.subscribe((mirror) => {
      if (this.disposed || !this.mirrorRunning) return;
      this.lastMirror = mirror;
      // Before anything else hears of a reset, so whatever names cameras by grant holds first.
      this.noteReset(mirror);
      this.noteConnection(mirror);
      this.activeEvents?.handle.live.setMirror(mirror);
      if (!mirror.cursor) return;
      this.publishFrom(mirror);
    }));
    // The mirror follows the phase: it runs only while signed in, and starts once per signed-in period.
    this.unsubscribers.push(this.state.subscribe((state) => this.followPhase(state)));
    this.recorder = readable<Recorder | null>(null, (set) => {
      let last: Recorder | null | undefined;
      return this.state.subscribe((state) => {
        const next = recorderOf(state);
        const same = next === null || last == null ? next === last : next.info === last.info && next.session === last.session;
        if (same) return;
        last = next;
        set(next);
      });
    });
    this.viewingRules = viewingRules(this.viewing);
  }

  subscribe(run: Subscriber<SessionState>, invalidate?: () => void): Unsubscriber {
    return this.state.subscribe(run, invalidate);
  }

  /** The state right now, for code outside a component. */
  get current(): SessionState {
    return get(this.state);
  }

  /** Listen for the media's signed-out report and the page becoming visible, then read the session. */
  start(): Promise<void> {
    if (this.disposed) return Promise.resolve();
    if (!this.detach) {
      const media = this.options.media ?? (typeof window === 'undefined' ? undefined : window);
      const visibility = this.options.visibility ?? (typeof document === 'undefined' ? undefined : document);
      const network = this.options.network ?? (typeof window === 'undefined' ? undefined : window);
      const onMedia = () => this.reportSignedOut();
      // Back online: the start, or the event socket, is tried at once rather than at the end of its wait.
      const onOnline = () => {
        const state = this.current;
        if (state.phase === 'unreachable') void this.retry();
        else if (state.phase === 'signed-in') this.retryConnection();
      };
      const onVisible = () => {
        if (visibility?.visibilityState !== 'visible') return;
        // A sleeping tab's timers run late; the seconds left come from the clock at once.
        if (get(this.formState).waitSeconds > 0) this.tick();
        void this.refresh();
      };
      media?.addEventListener('sw-media-signed-out', onMedia);
      visibility?.addEventListener('visibilitychange', onVisible);
      network?.addEventListener('online', onOnline);
      this.detach = () => {
        media?.removeEventListener('sw-media-signed-out', onMedia);
        visibility?.removeEventListener('visibilitychange', onVisible);
        network?.removeEventListener('online', onOnline);
      };
    }
    return this.load();
  }

  /** Try the start again at once after the server could not be reached (Retry now, or back online). */
  retry(): Promise<void> {
    const state = this.current;
    if (this.disposed || state.phase !== 'unreachable' || state.retrying) return Promise.resolve();
    clearTimeout(this.startTimer);
    // A try asked for starts the wait after it again from 1 s.
    this.startBackoff.reset();
    this.state.set({ phase: 'unreachable', retrying: true, retryAt: null });
    return this.load();
  }

  /** Out of reach at start: the next try is set for the schedule's next wait, and said. */
  private unreachable() {
    clearTimeout(this.startTimer);
    if (this.disposed) return;
    const delay = this.startBackoff.delay();
    this.state.set({ phase: 'unreachable', retrying: false, retryAt: this.now() + delay });
    this.startTimer = setTimeout(() => {
      const state = this.current;
      if (this.disposed || state.phase !== 'unreachable' || state.retrying) return;
      this.state.set({ phase: 'unreachable', retrying: true, retryAt: null });
      void this.load();
    }, delay);
  }

  /**
   * Report that the session has ended, from anything that learns it outside the control client: the mirror's
   * `signedOut` callback, the media's `sw-media-signed-out` event, or a socket. Does nothing unless signed in.
   */
  readonly reportSignedOut = (): void => {
    const state = this.current;
    if (this.disposed || state.phase !== 'signed-in') return;
    if (this.signingOut) {
      this.endedWhileSigningOut = true;
      return;
    }
    this.end({ phase: 'ended', info: state.info, session: state.session });
  };

  /**
   * The sign-in generation while someone is signed in, null otherwise (behind the signed-out sheet too). Work that
   * belongs to a sign-in (Settings' writes, a camera's Remove) records it when it starts and is dropped, its answer
   * ignored, once it differs. The same person signing in again is a new generation.
   */
  signInGeneration(): number | null {
    return !this.disposed && this.current.phase === 'signed-in' ? this.generation : null;
  }

  /** Run `cleanup` every time the session ends or someone signs out, for protected data such as the mirror. */
  onSignedOut(cleanup: () => void): () => void {
    this.cleanups.add(cleanup);
    return () => { this.cleanups.delete(cleanup); };
  }

  /**
   * The server's time now, in microseconds: this device's clock moved by the offset `/info` gave when it was last
   * read (at each sign-in and each `refresh`). Footage times are the server's: compare them with this, never with
   * `Date.now()`. Before any `/info` it is this device's own time.
   */
  /** The server's clock minus this device's, in milliseconds: health times are read with it. */
  clockOffsetMs(): number {
    return this.clockOffsetUs / 1000;
  }

  serverNowUs(): number {
    return serverNowAt(this.now(), this.clockOffsetUs);
  }

  /**
   * Read `/session` again (role or grants may have changed), then `/info` for the server's clock only. A 401 ends the
   * session through the client.
   */
  async refresh(): Promise<void> {
    if (this.disposed || this.current.phase !== 'signed-in') return;
    const generation = this.generation;
    const run = ++this.refreshing;
    const result = await this.client.session();
    const state = this.current;
    if (result.ok && !this.disposed && state.phase === 'signed-in' && generation === this.generation && run === this.refreshing) {
      this.state.set({ ...state, session: result.value });
      this.accessRead(run, true);
    } else if (!result.ok && !this.disposed && generation === this.generation && run === this.refreshing) {
      this.accessRead(run, false);
    }
    if (!result.ok || this.disposed || generation !== this.generation || run !== this.refreshing) return;
    await this.readInfo(() => run === this.refreshing);
  }

  /** Reads `/info` alone: what the server can do now, for something that comes and goes while it runs (search). */
  refreshInfo(): Promise<void> {
    return this.readInfo(() => true);
  }

  private async readInfo(current: () => boolean): Promise<void> {
    if (this.disposed || this.current.phase !== 'signed-in') return;
    const generation = this.generation;
    const sent = this.now();
    const info = await this.client.info();
    const received = this.now();
    if (info.ok && !this.disposed && generation === this.generation && current()) {
      this.clockOffsetUs = serverOffsetUs(info.value.now_us, sent, received);
      const state = this.current;
      if (state.phase === 'signed-in' && !sameInfo(state.info, info.value)) {
        this.state.set({ ...state, info: info.value });
      }
    }
  }

  /** Redeem an invitation code. The code is held only for this call, or until the same code is retried after a network failure. */
  async signIn(typed: string): Promise<SignInOutcome> {
    if (get(this.formState).waitSeconds > 0) this.tick();
    const form = get(this.formState);
    if (this.disposed || form.busy) return { ok: false, problem: 'failed' };
    if (form.waitSeconds > 0) return { ok: false, problem: 'rate-limited' };
    const code = normalizeCode(typed);
    if (!code) return { ok: false, problem: 'empty' };
    const key = this.#retryKey?.code === code ? this.#retryKey.key : actionKey();
    this.#retryKey = undefined;
    this.formState.set({ busy: true, problem: null, waitSeconds: 0 });

    const result = await this.client.redeem({ code, name: this.options.deviceName() }, key);
    if (this.disposed) return { ok: false, problem: 'failed' };
    if (!result.ok) {
      const problem = problemFor(result);
      if (problem === 'unreachable') this.#retryKey = { code, key };
      if (problem === 'rate-limited') this.startWait(result.kind === 'api' ? result.retryAfter : undefined);
      else this.formState.set({ busy: false, problem, waitSeconds: 0 });
      return { ok: false, problem };
    }

    const read = await this.read();
    if (this.disposed) return { ok: false, problem: 'failed' };
    if (!read) {
      // A later read took over; it decides what happens next, so this attempt names no problem.
      this.formState.set(IDLE);
      return { ok: false, problem: 'failed' };
    }
    if (read.kind === 'signed-in') {
      this.formState.set(IDLE);
      this.begin(read.value);
      return { ok: true };
    }
    if (read.kind === 'unreachable') {
      // The cookie is set but the server went away; the start screen's tries finish signing in.
      this.formState.set(IDLE);
      this.unreachable();
      return { ok: true };
    }
    this.formState.set({ busy: false, problem: 'failed', waitSeconds: 0 });
    return { ok: false, problem: 'failed' };
  }

  /** Begin a visit to a demo server, from its sign-in page or from the sheet of a visit that has ended. */
  async startVisit(): Promise<boolean> {
    if (this.disposed || get(this.visit).busy) return false;
    this.visit.set({ busy: true, problem: null });
    const result = await this.client.startVisit();
    const read = result.ok ? await this.read() : null;
    if (this.disposed) return false;
    if (read?.kind === 'signed-in') {
      this.begin(read.value);
      return true;
    }
    this.visit.set({ busy: false, problem: result.ok ? DEMO.away : visitProblem(result) });
    return false;
  }

  /** Clear a problem sentence once someone edits the code. A rate limit's wait stays until it ends. */
  dismissProblem(): void {
    const form = get(this.formState);
    if (!this.disposed && form.problem && form.waitSeconds === 0 && !form.busy) this.formState.set(IDLE);
  }

  /**
   * Sign out: the server call, then the signed-out state. False when the recorder could not be reached. Calls made
   * while one is under way share it.
   */
  signOut(): Promise<boolean> {
    if (this.signingOut) return this.signingOut;
    const state = this.current;
    if (this.disposed) return Promise.resolve(false);
    if (state.phase !== 'signed-in' && state.phase !== 'ended') return Promise.resolve(true);
    this.endedWhileSigningOut = false;
    const attempt = (async () => {
      const result = await this.client.logout();
      this.signingOut = undefined;
      if (this.disposed) return result.ok;
      // A retry after the device was already revoked answers 401 and still clears the cookie.
      if (result.ok || (result.kind === 'api' && result.status === 401)) {
        this.end({ phase: 'signed-out' });
        return true;
      }
      if (this.endedWhileSigningOut) this.reportSignedOut();
      return false;
    })();
    this.signingOut = attempt;
    return attempt;
  }

  /** Stop listening, stop the countdown, stop the mirror and drop the store's own subscriptions. */
  dispose(): void {
    this.disposed = true;
    this.endBoxSettings();
    this.disposeEvents();
    this.lastMirror = null;
    this.stopMirror();
    for (const unsubscribe of this.unsubscribers.splice(0)) unsubscribe();
    this.generation++;
    this.#retryKey = undefined;
    this.detach?.();
    this.detach = undefined;
    clearTimeout(this.waitTimer);
    clearTimeout(this.startTimer);
    this.stopLinkProbe();
    this.reading++;
  }

  private followPhase(state: SessionState) {
    if (this.disposed) return;
    if (state.phase === 'signed-in') {
      if (!this.mirrorRunning) {
        this.mirrorRunning = true;
        this.mirror.start();
      }
      this.syncEvents(state.info);
      if (!this.stopBoxSettings && this.options.boxSettings) {
        this.stopBoxSettings = followBoxSettings(this.device, this.viewingRules, this.options.boxSettings);
      }
      return;
    }
    this.endBoxSettings();
    this.disposeEvents();
    this.lastMirror = null;
    this.stopMirror();
    this.publishStill(NO_STILL);
    if (get(this.healthState) !== NO_HEALTH) this.healthState.set(NO_HEALTH);
    if (get(this.footageState) !== null) this.footageState.set(null);
    if (get(this.zonesState) !== NO_ZONES) this.zonesState.set(NO_ZONES);
    if (get(this.talkingState) !== NO_TALKING) this.talkingState.set(NO_TALKING);
    if (state.phase !== 'ended' && get(this.viewingState) !== null) this.viewingState.set(null);
    if (state.phase !== 'ended' && get(this.modeState) !== null) this.modeState.set(null);
    if (get(this.removalsState) !== NO_REMOVALS) this.removalsState.set(NO_REMOVALS);
    if (get(this.versionsState) !== NO_VERSIONS) this.versionsState.set(NO_VERSIONS);
    if (get(this.peopleState) !== null) this.peopleState.set(null);
    if (get(this.resnapshotState) !== 0) this.resnapshotState.set(0);
    if (get(this.entriesState) !== null) this.entriesState.set(null);
    if (state.phase !== 'ended') {
      this.catalogState.set(null);
      if (get(this.goneState) !== NO_GONE) this.goneState.set(NO_GONE);
    }
  }

  private get device(): Readable<DeviceSettings> {
    return this.options.device ?? deviceSettings;
  }

  private endBoxSettings() {
    this.stopBoxSettings?.();
    this.stopBoxSettings = null;
  }

  /**
   * The Viewing item belongs to the sign-in and the mirror entries it came with: forgotten on a
   * new sign-in and when the mirror throws its entries away, so the rules are the defaults until this server's
   * item arrives, and a writer never starts from another installation's.
   */
  private forgetViewing() {
    this.publishedViewing = UNSET;
    if (get(this.viewingState) !== null) this.viewingState.set(null);
    this.publishedMode = UNSET;
    if (get(this.modeState) !== null) this.modeState.set(null);
  }

  private syncEvents(info: Info) {
    if (!analysisAvailable(info)) {
      if (this.activeEvents) {
        this.activeEvents.handle.live.setInfo(info);
        this.disposeEvents();
      }
      return;
    }
    if (this.activeEvents) {
      this.activeEvents.handle.live.setInfo(info);
      return;
    }
    const created = this.makeEvents(info);
    this.activeEvents = created;
    if (this.lastMirror) created.handle.live.setMirror(this.lastMirror);
    this.eventsState.set(created.handle);
  }

  private makeEvents(info: Info): { readonly handle: SessionEvents; readonly dispose: () => void } {
    const live = new LiveIncidents({
      info,
      fetchIncident: (id, signal) => this.client.incident(id, signal),
      clock: this.clock,
    });
    live.setGoneCameras(get(this.goneState));
    const owned = new Set<{ dispose(): void }>();
    let ended = false;
    const track = <T extends { dispose(): void }>(loader: T): T => {
      if (ended) {
        loader.dispose();
        return loader;
      }
      owned.add(loader);
      const original = loader.dispose.bind(loader);
      loader.dispose = () => {
        owned.delete(loader);
        original();
      };
      return loader;
    };
    const handle: SessionEvents = {
      live,
      history: (opts) => track(new IncidentHistory({
        live,
        fetchIncidents: opts?.fetchIncidents ?? ((query, signal) => this.client.incidents(query, signal)),
        clock: opts?.clock ?? this.clock,
      })),
      dayCounts: (opts) => track(new DayCounts({
        live,
        fetchDays: opts?.fetchDayCounts ?? ((query, signal) => this.client.activityDays(query, signal)),
        clock: opts?.clock ?? this.clock,
      })),
      activityBuckets: (opts) => track(new ActivityBuckets({
        live,
        fetchActivity: opts?.fetchActivity ?? ((query, signal) => this.client.activity(query, signal)),
        clock: opts?.clock ?? this.clock,
      })),
      arrivals: (filter) => track(new Arrivals({ live, filter })),
      own: (thing) => track(thing),
    };
    return {
      handle,
      dispose: () => {
        if (ended) return;
        ended = true;
        for (const loader of [...owned]) loader.dispose();
        owned.clear();
        live.dispose();
      },
    };
  }

  private disposeEvents() {
    const current = this.activeEvents;
    this.activeEvents = null;
    if (current) current.dispose();
    if (!this.disposed && get(this.eventsState) !== null) this.eventsState.set(null);
  }

  private stopMirror() {
    this.forgetPublished();
    if (!this.mirrorRunning) return;
    this.mirrorRunning = false;
    this.mirror.stop();
  }

  /**
   * Read `/session` again after a refused operation (a 403): `access` is `checking` until it
   * answers, and what the new session allows decides what a screen shows, so one refusal is not taken as demotion.
   */
  async checkAccess(): Promise<void> {
    if (this.disposed || this.current.phase !== 'signed-in') return;
    // Admin content reopens only once a read of /session started from here on has succeeded for this sign-in.
    if (this.accessCheckFrom === null) this.accessCheckFrom = this.refreshing;
    this.accessCheckFailed = false;
    const reset = get(this.grantsState).reset;
    if (this.awaitingGrants && reset !== null) {
      // A reset's check (Try Again after it failed): its grants read, at once. It reads /session, so it settles a
      // 403's check too.
      this.grantsCheckFailed = false;
      this.grantsFailures = 0;
      this.publishAccess();
      this.readGrants(reset);
      return;
    }
    this.publishAccess();
    await this.refresh();
  }

  /** A read of `/session` numbered `run` was applied (`ok`) or failed as the latest: it settles an open access check only if it started after it. */
  private accessRead(run: number, ok: boolean) {
    if (this.accessCheckFrom === null || run <= this.accessCheckFrom) return;
    if (ok) this.accessCheckFrom = null;
    this.accessCheckFailed = !ok;
    this.publishAccess();
  }

  /** Tries the event socket again at once (Settings' Retry Now) while the mirror waits to retry. */
  retryConnection(): void {
    if (this.disposed || !this.mirrorRunning) return;
    this.mirror.retryNow?.();
  }

  private publishAccess() {
    const failed = (this.accessCheckFrom !== null && this.accessCheckFailed) || (this.awaitingGrants && this.grantsCheckFailed);
    const next: Access = failed ? 'check-failed' : this.awaitingGrants || this.accessCheckFrom !== null ? 'checking' : 'current';
    if (get(this.accessState) !== next) this.accessState.set(next);
  }

  /** The socket's state for `connection`, and a reset that threw the entries away for `access`. */
  private noteConnection(mirror: MirrorState) {
    const discards = mirror.discards ?? 0;
    if (this.seenDiscards !== null && discards > this.seenDiscards && this.publishedResets !== null) {
      this.awaitingGrants = true;
      this.grantsCheckFailed = false;
      this.publishAccess();
    }
    // People go with the permission that showed them: when the mirror throws its entries away, the
    // store clears, and only the fresh snapshot's people are published again.
    if (this.seenDiscards !== null && discards > this.seenDiscards) {
      this.publishedPeople = UNSET;
      if (get(this.peopleState) !== null) this.peopleState.set(null);
      this.forgetViewing();
    }
    this.seenDiscards = discards;
    // A reset from the server is no lost link: its retry and new snapshot show nothing.
    if (mirror.phase === 'retrying' && mirror.lost !== false) this.socketLost = true;
    else if (mirror.phase === 'connected') this.socketLost = false;
    const down = this.socketLost && mirror.phase !== 'connected';
    const retryAt = mirror.phase === 'retrying' ? mirror.retryAt ?? null : null;
    const current = get(this.connectionState);
    const since = down ? current.since ?? this.now() : null;
    if (current.down !== down || current.retryAt !== retryAt) {
      this.connectionState.set(down ? { down, retryAt, since, unreachable: current.down && current.unreachable === true } : CONNECTED);
    }
    if (!down) this.stopLinkProbe();
    else if (!current.down) {
      // The drop's own check, at once: a session the server ended (a 401) ends here before the mirror tries its socket
      // again, as the mirror's own check did. Only a 401 from it decides anything.
      this.probeLink(false);
      // "Reconnecting…" for the first 3 s; then whether the server is there at all decides, from a check
      // sent then (one still out from the drop is replaced, so its deadline counts from 3 s: the banner at 8 s at most).
      this.cancelLinkProbe = this.clock.after(OFFLINE_AFTER_MS, () => {
        this.cancelLinkProbe = null;
        this.probeLink(true);
      });
    } else if (this.cancelLinkProbe === null && mirror.phase === 'retrying' && retryAt !== null && retryAt !== current.retryAt) {
      // Each of the mirror's rounds after that asks again, unless the last check is still out: the server may have
      // gone, or come back.
      this.probeLink(true);
    }
  }

  /**
   * Asks `/info` whether the server is there, within its deadline, one check at a time. Any
   * answer says it is (a 401 ends the session); no answer says it is not, and with no media socket open either that is
   * the banner. Only a check that `decides` says so: the drop's own check only looks for a 401, and a deciding check
   * replaces it if it is still out; otherwise a check still out is left to finish.
   */
  private probeLink(decides: boolean) {
    if (this.disposed) return;
    const out = this.linkProbe;
    if (out !== null) {
      if (out.decides || !decides) return;
      this.linkProbe = null;
      out.cancelDeadline();
      out.controller.abort();
    }
    const probe = { controller: new AbortController(), cancelDeadline: () => {}, decides };
    this.linkProbe = probe;
    const finish = (result: Awaited<ReturnType<Control['info']>> | null) => {
      if (this.linkProbe !== probe) return;
      probe.cancelDeadline();
      this.linkProbe = null;
      if (!get(this.connectionState).down) return;
      if (result && !result.ok && result.kind === 'api' && result.status === 401) {
        this.reportSignedOut();
        return;
      }
      if (!probe.decides) return;
      this.probeFailed = result === null || (!result.ok && result.kind === 'network');
      this.followReach();
    };
    probe.cancelDeadline = this.clock.after(PROBE_DEADLINE_MS, () => {
      probe.controller.abort();
      finish(null);
    });
    let running: Promise<Awaited<ReturnType<Control['info']>>>;
    try { running = Promise.resolve(this.client.info(probe.controller.signal)); } catch { running = Promise.reject(new Error('The check failed.')); }
    running.then(finish, () => finish(null));
  }

  /**
   * Out of reach while the socket is down, the last check found no server and no media socket is open: recomputed
   * when a check finishes and when media opens or closes.
   */
  private followReach() {
    const current = get(this.connectionState);
    if (!current.down) return;
    const unreachable = this.probeFailed && !this.mediaLink.open();
    if (current.unreachable !== unreachable) this.connectionState.set({ ...current, unreachable });
  }

  private stopLinkProbe() {
    this.cancelLinkProbe?.();
    this.cancelLinkProbe = null;
    const probe = this.linkProbe;
    this.linkProbe = null;
    probe?.cancelDeadline();
    probe?.controller.abort();
    this.probeFailed = false;
  }

  /** A reset started (or its snapshot arrived without its start being seen): the grants are not known to be current. */
  private noteReset(mirror: MirrorState) {
    if (this.publishedResets === null) return;
    const latest = get(this.grantsState).reset ?? this.publishedResets;
    if (mirror.resets === latest) return;
    this.dropGrantsRead();
    this.grantsState.set({ reset: mirror.resets, ready: false });
  }

  /** Reads `/session` for the reset `reset` once its snapshot is published, until a read succeeds or a newer reset or sign-in takes over. */
  private readGrants(reset: number) {
    this.dropGrantsRead();
    if (this.disposed) return;
    const generation = this.generation;
    const run = this.grantsRun;
    const read = ++this.refreshing;
    void this.client.session().then((result) => {
      if (this.disposed || generation !== this.generation || run !== this.grantsRun) return;
      const state = this.current;
      if (state.phase !== 'signed-in') return;
      if (result.ok && read === this.refreshing) {
        this.state.set({ ...state, session: result.value });
        this.accessRead(read, true);
        this.grantsFailures = 0;
        this.grantsState.set({ reset, ready: true });
        this.awaitingGrants = false;
        this.grantsCheckFailed = false;
        this.publishAccess();
        return;
      }
      // A 401 ends the session through the client.
      if (!result.ok && result.kind === 'api' && result.status === 401) return;
      if (!result.ok) {
        // Failed (not only superseded): the check says so and offers Try Again, while it is still tried again here.
        this.grantsCheckFailed = true;
        if (read === this.refreshing) this.accessRead(read, false);
        this.publishAccess();
      }
      // It failed, or a later read of /session went out meanwhile: read again.
      const delay = Math.min(GRANTS_RETRY_CAP_MS, GRANTS_RETRY_BASE_MS * 2 ** this.grantsFailures);
      this.grantsFailures++;
      this.cancelGrantsRetry = this.clock.after(delay, () => {
        this.cancelGrantsRetry = null;
        if (run === this.grantsRun) this.readGrants(reset);
      });
    });
  }

  private dropGrantsRead() {
    this.grantsRun++;
    this.cancelGrantsRetry?.();
    this.cancelGrantsRetry = null;
  }

  /** Adds the cameras that left the catalog to `goneCameras`, and takes out those back in it. */
  private followGone(previous: readonly CatalogCamera[] | null, next: readonly CatalogCamera[]) {
    const gone = get(this.goneState);
    const listed = new Set(next.map((camera) => camera.id));
    const left = previous ? previous.filter((camera) => !listed.has(camera.id)).map((camera) => camera.id) : [];
    const back = [...gone].filter((id) => listed.has(id));
    if (!left.length && !back.length) return;
    const updated = new Set(gone);
    for (const id of back) updated.delete(id);
    for (const id of left) updated.add(id);
    this.goneState.set(updated.size ? updated : NO_GONE);
    // The loaders drop what they hold of the cameras that left.
    this.activeEvents?.handle.live.setGoneCameras(get(this.goneState));
  }

  private forgetPublished() {
    this.publishedCatalog = UNSET;
    this.publishedOrder = UNSET;
    this.publishedHealth = UNSET;
    this.publishedFootage = UNSET;
    this.publishedZones = UNSET;
    this.publishedTalking = UNSET;
    this.publishedViewing = UNSET;
    this.publishedMode = UNSET;
    this.publishedRemovals = UNSET;
    this.publishedVersions = UNSET;
    this.publishedTracks = UNSET;
    this.publishedPeople = UNSET;
    this.publishedResets = null;
    this.dropGrantsRead();
    this.grantsFailures = 0;
    if (get(this.grantsState) !== GRANTS_CURRENT) this.grantsState.set(GRANTS_CURRENT);
    this.seenDiscards = null;
    this.socketLost = false;
    this.awaitingGrants = false;
    this.grantsCheckFailed = false;
    this.accessCheckFrom = null;
    this.accessCheckFailed = false;
    this.publishAccess();
    if (get(this.connectionState) !== CONNECTED) this.connectionState.set(CONNECTED);
    this.stopLinkProbe();
  }

  /**
   * Publishes the catalog only when the catalog changed and health only when health changed. A resnapshot gives
   * every kind new maps, so the values are compared too: the same cameras, or the same health, publish nothing.
   */
  private publishFrom(mirror: MirrorState) {
    const shown = get(this.entriesState)?.kinds;
    if (!shown || [...new Set([...shown.keys(), ...mirror.kinds.keys()])].some((kind) => !LIVE_KINDS.has(kind) && shown.get(kind) !== mirror.kinds.get(kind))) {
      this.entriesState.set(mirror);
    }
    // The catalog follows the server's camera order when it has one, so a new order publishes it too.
    const catalog = mirror.kinds.get('catalog');
    const order = mirror.kinds.get('camera_order');
    if (catalog !== this.publishedCatalog || order !== this.publishedOrder) {
      this.publishedCatalog = catalog;
      this.publishedOrder = order;
      const next = catalogFrom(mirror);
      const current = get(this.catalogState);
      if (current === null || !sameCatalog(current, next)) {
        this.followGone(current, next);
        this.catalogState.set(next);
      }
    }
    const health = mirror.kinds.get('health');
    if (health !== this.publishedHealth) {
      const previous = this.publishedHealth;
      this.publishedHealth = health;
      const current = get(this.healthState);
      if (previous === UNSET || current === NO_HEALTH || !sameEntries(previous, health)) this.healthState.set(healthFrom(mirror));
    }
    const footage = mirror.kinds.get('footage');
    if (footage !== this.publishedFootage) {
      const previous = this.publishedFootage;
      this.publishedFootage = footage;
      if (previous === UNSET || get(this.footageState) === null || !sameEntries(previous, footage)) this.footageState.set(footageFrom(mirror));
    }
    const zones = mirror.kinds.get('zone');
    if (zones !== this.publishedZones) {
      const previous = this.publishedZones;
      this.publishedZones = zones;
      if (previous === UNSET || !sameEntries(previous, zones)) {
        const next = zonesFrom(mirror);
        this.zonesState.set(next.size ? next : NO_ZONES);
      }
    }
    const talking = mirror.kinds.get('talking');
    if (talking !== this.publishedTalking) {
      this.publishedTalking = talking;
      this.talkingState.set(talking ? talkingFrom(mirror) : NO_TALKING);
    }
    const viewing = mirror.kinds.get('viewing');
    if (viewing !== this.publishedViewing) {
      this.publishedViewing = viewing;
      this.viewingState.set(viewingFrom(viewing));
    }
    const mode = mirror.kinds.get('mode');
    if (mode !== this.publishedMode) {
      this.publishedMode = mode;
      this.modeState.set(modeFrom(mode));
    }
    const removals = mirror.kinds.get('removal');
    if (removals !== this.publishedRemovals) {
      const previous = this.publishedRemovals;
      this.publishedRemovals = removals;
      if (previous === UNSET || !sameEntries(previous, removals)) {
        const next = removalsFrom(mirror);
        this.removalsState.set(next.size ? next : NO_REMOVALS);
      }
    }
    const versions = mirror.kinds.get('camera');
    if (versions !== this.publishedVersions) {
      this.publishedVersions = versions;
      const next = cameraVersionsFrom(mirror);
      const current = get(this.versionsState);
      if (next.size !== current.size || [...next].some(([id, version]) => current.get(id) !== version)) {
        this.versionsState.set(next.size ? next : NO_VERSIONS);
      }
    }
    const people = (['user', 'device', 'key'] as const).map((kind) => mirror.kinds.get(kind));
    const before = this.publishedPeople;
    if (before === UNSET || people.some((kinds, i) => kinds !== before[i])) {
      this.publishedPeople = people;
      if (before === UNSET || get(this.peopleState) === null || people.some((kinds, i) => !sameEntries(kinds, before[i]) || !sameVersions(kinds, before[i]))) {
        this.peopleState.set(peopleFrom(mirror));
      }
    }
    const tracks = mirror.kinds.get('track');
    if (tracks !== this.publishedTracks) {
      this.publishedTracks = tracks;
      this.publishStill(stillFrom(tracks));
    }
    // A complete state after a reset is a new snapshot: counted once it is published, after the footage it brought.
    if (this.publishedResets === null) this.publishedResets = mirror.resets;
    else if (mirror.resets !== this.publishedResets) {
      this.publishedResets = mirror.resets;
      this.resnapshotState.update((count) => count + 1);
      this.readGrants(mirror.resets);
    }
  }

  private publishStill(next: ReadonlyMap<string, number | null>) {
    if (sameStill(this.still, next)) return;
    this.still = next;
    this.options.stillTracks?.(next);
  }

  private watch(send: typeof fetch): typeof fetch {
    return async (input, init) => {
      const generation = this.generation;
      const response = await send(input, init);
      if (response.status === 401 && !get(this.demo) && await reasonIn(response.clone()) === DEMO_REASON) this.demo.set(true);
      if (response.status === 401 && !this.disposed && generation === this.generation && !NOT_SESSION_PATHS.has(requestPath(input))) {
        this.reportSignedOut();
      }
      if (response.status === 403 && await reasonIn(response.clone()) === FULL_SIGN_IN && !this.disposed && generation === this.generation) {
        this.fullSignIn.set(true);
      }
      return response;
    };
  }

  /** Read `/session`, then `/info`. Null when a later read or the end of the session superseded this one. */
  private async read(): Promise<Read | null> {
    const run = ++this.reading;
    const session = await this.client.session();
    if (run !== this.reading) return null;
    if (!session.ok) return session.kind === 'api' && session.status === 401 ? { kind: 'signed-out' } : { kind: 'unreachable' };
    const sent = this.now();
    const info = await this.client.info();
    const received = this.now();
    if (run !== this.reading) return null;
    if (!info.ok) return info.kind === 'api' && info.status === 401 ? { kind: 'signed-out' } : { kind: 'unreachable' };
    this.clockOffsetUs = serverOffsetUs(info.value.now_us, sent, received);
    return { kind: 'signed-in', value: { info: info.value, session: session.value } };
  }

  private async load(): Promise<void> {
    const read = await this.read();
    if (!read || this.disposed) return;
    if (read.kind !== 'unreachable') {
      clearTimeout(this.startTimer);
      this.startBackoff.reset();
    }
    if (read.kind === 'signed-in') this.begin(read.value);
    else if (read.kind === 'signed-out') this.state.set({ phase: 'signed-out' });
    else this.unreachable();
  }

  private begin(value: Signed) {
    this.generation++;
    if (value.info.demo) this.demo.set(true);
    this.visit.set(NO_VISIT);
    this.fullSignIn.set(false);
    this.#retryKey = undefined;
    // A new sign-in always starts with a fresh LiveIncidents (and never reuses one from an earlier sign-in).
    this.disposeEvents();
    // The catalog kept behind the sheet belongs to the person who was signed in, with the reach they had. It is kept
    // only for the same admin on the same installation (an admin sees every camera); anyone else, the same person on
    // another installation, the same person now with another role, or a viewer whose grants may have narrowed, sees
    // nothing until their own first snapshot, so no camera outside their reach is ever shown.
    const previous = recorderOf(this.current);
    const same = previous !== null && previous.info.id === value.info.id && previous.session.user_id === value.session.user_id
      && previous.session.role === value.session.role && value.session.role === 'admin';
    if (previous && !same) {
      this.catalogState.set(null);
      if (get(this.goneState) !== NO_GONE) this.goneState.set(NO_GONE);
      this.forgetPublished();
    }
    this.forgetViewing();
    this.state.set({ phase: 'signed-in', ...value });
  }

  private end(next: Extract<SessionState, { phase: 'ended' | 'signed-out' }>) {
    this.generation++;
    this.fullSignIn.set(false);
    // Why a visit didn't begin is old news once it, or the sheet it was on, is left.
    this.visit.set(NO_VISIT);
    this.#retryKey = undefined;
    this.reading++;
    for (const cleanup of [...this.cleanups]) {
      try { cleanup(); } catch { /* One owner's failure must not keep protected data alive for the others. */ }
    }
    this.options.dropPictures?.();
    if (get(this.formState).waitSeconds === 0) this.formState.set(IDLE);
    this.state.set(next);
  }

  private startWait(retryAfter: number | undefined) {
    if (this.disposed) return;
    const seconds = retryAfter !== undefined && retryAfter > 0 ? retryAfter : DEFAULT_WAIT_SECONDS;
    this.waitUntil = this.now() + seconds * 1000;
    this.tick();
  }

  private readonly tick = () => {
    clearTimeout(this.waitTimer);
    if (this.disposed) return;
    const left = this.waitUntil - this.now();
    const seconds = Math.ceil(left / 1000);
    if (seconds <= 0) {
      this.formState.set(IDLE);
      return;
    }
    // An extra tick (a wake or an attempt during the wait) publishes nothing when the second has not changed.
    const form = get(this.formState);
    if (form.problem !== 'rate-limited' || form.waitSeconds !== seconds || form.busy) {
      this.formState.set({ busy: false, problem: 'rate-limited', waitSeconds: seconds });
    }
    this.waitTimer = setTimeout(this.tick, left - (seconds - 1) * 1000);
  };
}
