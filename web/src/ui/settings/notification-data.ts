// Where Settings → Notifications gets its data:
// - rules and channels from the admin mirror (kinds `notification_rule` and `notification_channel`), and the configured
//   cameras (`camera`) for their names, each as a map by ID that changes only when its kind changed;
// - recent deliveries from `GET /notification-deliveries`, which no mirror carries: one feed per session, read while
//   something in Settings watches it (the sidebar's attention or the page). Each read is one poll: the newest few of
//   every channel for Recent (or `DELIVERIES_ALL` while Show All is open), and each channel's own newest
//   (`CHANNEL_LIMIT`) for its status, so another channel's deliveries never hide a failure. It
//   reads only while this person is an admin with access current, the server answers and the page is visible; losing
//   any of them cancels a read in flight, and a 403 asks the session to check access. Reads coalesce: a refresh
//   while one is out is that one, unless it asks for a fresh answer, which follows it.
import { derived, get, readable, type Readable } from 'svelte/store';
import type { NotificationDelivery } from '../../lib/sw/api';
import type { Result } from '../../lib/sw/control';
import { itemsIn } from '../mirror-items';
import type { SessionStore } from '../session';
import { notificationsAttention, receiverDetails } from './notifications';
import { NO_ATTENTION, type Attention } from './sections';

/** How many of every channel's newest deliveries Recent reads. */
export const RECENT_LIMIT = 20;
/** How many of one channel's newest deliveries its status reads. */
export const CHANNEL_LIMIT = 20;
/** The most the server lists at once, for Show All. */
export const DELIVERIES_ALL = 500;
/** How often the feed reads again while it is watched. */
export const DELIVERIES_POLL_MS = 30_000;

/** One mirror kind's items by ID, as versioned items. */
export function mirrorItems<K extends 'notification_rule' | 'notification_channel' | 'camera'>(session: SessionStore, kind: K) {
  return derived(session.entries, (state) => itemsIn(state, kind));
}

/**
 * What the feed knows. `recent` is every channel's newest (null before the first read), read with `recentLimit`;
 * `byChannel` is each channel's own newest, for its status; `since` is when this client knew a channel's receiver was
 * replaced (server time, µs), so what was queued for the old one doesn't count.
 */
export type Deliveries = {
  readonly recent: readonly NotificationDelivery[] | null;
  readonly recentLimit: number;
  /**
   * The opening of Show All (`showAll().opening`) that `recent` was read for, null when it was read for the compact
   * list: an expanded list shows only its own opening's answer.
   */
  readonly recentOpening: number | null;
  readonly byChannel: ReadonlyMap<string, readonly NotificationDelivery[]> | null;
  readonly since: ReadonlyMap<string, number>;
  /** The last read didn't succeed. */
  readonly failed: boolean;
  /** This person is an admin with access current: only then are deliveries read or a status shown. */
  readonly allowed: boolean;
  /** The page is visible: while it is hidden nothing is read, and the sidebar's dot isn't shown from older figures. */
  readonly visible: boolean;
};

type DeliveriesFeed = Readable<Deliveries> & {
  /** Reads now; while a read is out, that read is the answer, unless `fresh` asks for one after it (after a test). */
  refresh(fresh?: boolean): void;
  /** Show All: Recent reads `DELIVERIES_ALL` while any caller holds it open; returns how to let go, and which opening this is. */
  showAll(): (() => void) & { readonly opening: number };
  /**
   * This client replaced the channel's receiver, making `version`: what finished before now doesn't count. The mirror
   * reporting the same replacement (or this reporting one the mirror already did) doesn't move the cutoff again.
   */
  receiverReplaced(id: string, version: number): void;
};

type Visibility = EventTarget & { readonly visibilityState: string };
type FeedOptions = { readonly pollMs?: number; readonly visibility?: Visibility | null };

const NOTHING: Deliveries = { recent: null, recentLimit: RECENT_LIMIT, recentOpening: null, byChannel: null, since: new Map(), failed: false, allowed: false, visible: true };
const feeds = new WeakMap<SessionStore, DeliveriesFeed>();

/** The session's deliveries feed, shared by the sidebar's attention and the page. */
export function deliveriesFor(session: SessionStore, options: FeedOptions = {}): DeliveriesFeed {
  const known = feeds.get(session);
  if (known) return known;
  const pollMs = options.pollMs ?? DELIVERIES_POLL_MS;
  const visibility = options.visibility === undefined ? (typeof document === 'undefined' ? null : document) : options.visibility;
  let wide = 0;
  /** Counts Show All's openings: the newest is the one a wide read is for. */
  let openings = 0;
  let since = new Map<string, number>();
  /** The version each cutoff is for, so one replacement moves it once. */
  let sinceVersions = new Map<string, number>();
  /** The sign-in generation the cutoffs belong to: another one starts without them. */
  let sinceGeneration: number | null = null;
  /** Sets `id`'s cutoff to now for the replacement that made `version`, unless that one already set it. */
  const cut = (id: string, version: number): boolean => {
    if ((sinceVersions.get(id) ?? -1) >= version) return false;
    const generation = session.signInGeneration();
    if (generation !== sinceGeneration) {
      since = new Map();
      sinceVersions = new Map();
      sinceGeneration = generation;
    }
    since = new Map(since).set(id, session.serverNowUs());
    sinceVersions = new Map(sinceVersions).set(id, version);
    return true;
  };
  const forget = () => {
    since = new Map();
    sinceVersions = new Map();
    sinceGeneration = null;
  };
  let hooks: { refresh: (fresh: boolean) => void; widened: () => void; replaced: () => void } | null = null;

  const store = readable<Deliveries>(NOTHING, (set) => {
    // Cutoffs set under another sign-in (before the feed lost its last subscriber) never apply to this one.
    if (sinceGeneration !== null && sinceGeneration !== session.signInGeneration()) forget();
    let current: Deliveries = { ...NOTHING, since };
    const publish = (next: Partial<Deliveries>) => {
      current = { ...current, ...next };
      set(current);
    };
    let timer: ReturnType<typeof setTimeout> | undefined;
    let out: AbortController | null = null;
    let again = false;
    let run = 0;
    let channels: readonly string[] = [];

    const allowed = () => session.signInGeneration() !== null && get(session.recorder)?.session.role === 'admin' && get(session.access) === 'current';
    const visible = () => (visibility?.visibilityState ?? 'visible') === 'visible';
    const active = () => allowed() && !get(session.connection).down && visible();

    /** Stops what is out and what is due: a read in flight is cancelled and its answer ignored. */
    const halt = () => {
      clearTimeout(timer);
      timer = undefined;
      run++;
      out?.abort();
      out = null;
      again = false;
    };
    const schedule = () => {
      clearTimeout(timer);
      timer = setTimeout(() => { read(); }, pollMs);
    };
    const forbidden = (result: Result<unknown>) => !result.ok && result.kind === 'api' && result.status === 403;

    function read() {
      clearTimeout(timer);
      if (!active()) {
        halt();
        return;
      }
      const mine = ++run;
      const generation = session.signInGeneration();
      out?.abort();
      const controller = new AbortController();
      out = controller;
      const limit = wide > 0 ? DELIVERIES_ALL : RECENT_LIMIT;
      const opening = wide > 0 ? openings : null;
      const ids = [...channels];
      const stillAsked = () => mine === run && !controller.signal.aborted && session.signInGeneration() === generation;
      // A live 403 is acted on as it arrives: the session checks this person's access, the rest of
      // this poll is cancelled, and the feed stops until access is current again.
      const ask = (query: { limit: number; channel_id?: string }) => session.client.notificationDeliveries(query, controller.signal).then((result) => {
        if (forbidden(result) && stillAsked()) {
          halt();
          publish({ failed: true });
          void session.checkAccess();
        }
        return result;
      });
      void Promise.all([
        ask({ limit }),
        ...ids.map((id) => ask({ channel_id: id, limit: CHANNEL_LIMIT })),
      ]).then(([recent, ...each]) => {
        // An answer from an earlier sign-in, one asked for before what is out now, or a poll a 403 stopped, is never shown.
        if (!stillAsked()) return;
        out = null;
        const byChannel = new Map(current.byChannel ?? []);
        ids.forEach((id, i) => { const result = each[i]; if (result.ok) byChannel.set(id, result.value.items); });
        for (const id of byChannel.keys()) if (!channels.includes(id)) byChannel.delete(id);
        publish({
          recent: recent.ok ? recent.value.items : current.recent,
          recentLimit: recent.ok ? limit : current.recentLimit,
          recentOpening: recent.ok ? opening : current.recentOpening,
          byChannel,
          failed: !recent.ok || each.some((result) => !result.ok),
        });
        if (again) {
          again = false;
          read();
        } else {
          schedule();
        }
      });
    }

    function refresh(fresh: boolean) {
      if (!active()) return;
      if (out) {
        if (fresh) again = true;
        return;
      }
      read();
    }
    hooks = {
      refresh,
      // Show All opened or closed: what is out was asked with the other limit, so a new read replaces it at once.
      widened: () => { if (active()) read(); },
      replaced: () => publish({ since }),
    };

    /** The sign-in generation the feed's figures belong to: another one starts it again, empty. */
    let generation: number | null | undefined;
    /** Whether reads may happen now: what `follow` last found. */
    let was = false;

    // First the channels, so the first read already asks for each one's own deliveries.
    // The channels: a new one is read; a receiver whose public details changed starts its status again.
    let details = new Map<string, string>();
    const stopChannels = mirrorItems(session, 'notification_channel').subscribe((items) => {
      const next = new Map([...items].map(([id, item]) => [id, receiverDetails(item.value)] as const));
      let moved = false;
      for (const [id, words] of next) {
        const before = details.get(id);
        if (before !== undefined && before !== words && cut(id, items.get(id)!.version)) moved = true;
      }
      for (const id of since.keys()) {
        if (!next.has(id)) {
          since = new Map(since);
          since.delete(id);
          sinceVersions = new Map(sinceVersions);
          sinceVersions.delete(id);
          moved = true;
        }
      }
      const added = [...next.keys()].some((id) => !details.has(id));
      details = next;
      channels = [...next.keys()];
      if (moved) publish({ since });
      if (added && was) refresh(true);
    });

    // Each condition the reads follow: the sign-in (its generation, so the same person signing in again starts afresh)
    // and its access, the event socket, the page's visibility.
    const follow = () => {
      const next = allowed() ? session.signInGeneration() : null;
      if (generation !== undefined && next !== null && next !== generation) {
        halt();
        was = false;
        forget();
        publish({ ...NOTHING, since });
      }
      if (next !== null) generation = next;
      if (current.allowed !== allowed() || current.visible !== visible()) publish({ allowed: allowed(), visible: visible() });
      const now = active();
      if (now && !was) read();
      if (!now && was) halt();
      was = now;
    };
    const stops = [
      session.subscribe(follow),
      session.recorder.subscribe(follow),
      session.access.subscribe(follow),
      session.connection.subscribe(follow),
    ];
    const onVisibility = () => follow();
    visibility?.addEventListener('visibilitychange', onVisibility);

    return () => {
      halt();
      hooks = null;
      visibility?.removeEventListener('visibilitychange', onVisibility);
      for (const stop of stops) stop();
      stopChannels();
    };
  });

  const feed: DeliveriesFeed = {
    subscribe: store.subscribe,
    refresh: (fresh = false) => hooks?.refresh(fresh),
    showAll: () => {
      wide++;
      const opening = ++openings;
      hooks?.widened();
      let open = true;
      return Object.assign(() => {
        if (!open) return;
        open = false;
        wide--;
        hooks?.widened();
      }, { opening });
    },
    receiverReplaced: (id, version) => {
      if (cut(id, version)) hooks?.replaced();
    },
  };
  feeds.set(session, feed);
  return feed;
}

/** Notifications' attention in the sidebar: an amber dot while a channel is failing. */
export function notificationsAttentionFor(session: SessionStore): Readable<Attention> {
  return derived([deliveriesFor(session), mirrorItems(session, 'notification_channel')],
    ([deliveries, channels]) => (deliveries.allowed && deliveries.visible ? notificationsAttention(deliveries.byChannel, [...channels.keys()], deliveries.since) : NO_ATTENTION));
}
