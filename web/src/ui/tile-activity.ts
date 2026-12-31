// What a grid tile shows while an event is going on on its camera: an outline in the class colour and a
// chip at the top left naming the class. The class is the event's: an incident keeps every class seen during it, so it
// says what the event has been about, not what is in the picture at this instant. It comes from the incidents open now (`LiveIncidents.open`), and with
// Viewing's switch on from plain motion that ended a moment ago (`RecentMotion`); the class rule
// is the timeline's (`primaryEventClass`, `primaryClassLabel`), so a tile, a mark and an events row always agree.
// Plain TypeScript, tested without a browser.
import type { IncidentItem, TrackClass } from '../lib/sw/api';
import type { ClassParents } from './events/filter';
import type { LiveIncidents } from './events/live';
import type { PrimaryEventClass } from './timeline/events';
import { primaryClassLabel, primaryEventClass } from './timeline/track-events';

/** What one tile shows: the class whose colour the outline takes, and the chip's word for it. */
export type TileActivity = {
  /**
   * The highest-priority class of the camera's open incidents: person, then vehicle, animal, other; `motion` for plain
   * motion alone, only where plain motion lights tiles, drawn quieter and in a neutral colour.
   */
  readonly cls: PrimaryEventClass | 'unknown' | 'motion';
  /** The class word, or the species when the server names one (Deer), or the name `/info.classes` gives another code. */
  readonly label: string;
};

/** Below this tile width (CSS px) the chip keeps its dot and drops its word, as every tile chip does. */
export const ACTIVITY_WORDS_MIN_WIDTH = 220;

/** Each class's colour, from the tokens: the class colours, off-white for any other class, and the neutral motion colour. */
export const ACTIVITY_COLOUR: Readonly<Record<TileActivity['cls'], string>> = {
  person: 'var(--sw-person)',
  vehicle: 'var(--sw-vehicle)',
  animal: 'var(--sw-animal)',
  unknown: 'var(--sw-box-unknown)',
  motion: 'var(--sw-tile-motion)',
};

/**
 * What lights a tile beside object incidents: plain motion, when Viewing's switch is on (off by default), from
 * the camera's open incidents and from `recentMotion` (plain motion that ended a moment ago, see `RecentMotion`).
 */
export type ActivityOptions = {
  readonly plainMotion?: boolean;
  readonly recentMotion?: Iterable<Pick<IncidentItem, 'camera_id' | 'kind' | 'classes'>>;
};

/**
 * How long plain motion lights its tile after the movement stopped: 15 s from its `activity_end_us`. The server
 * publishes a motion incident once, already ended, 3 s after the last movement and up to 2 s more for its snapshot,
 * so a tile can only say there was movement a moment ago: it lights from the incident's
 * arrival, for about 10 s.
 */
export const MOTION_LIT_US = 15_000_000;

/**
 * The plain motion incidents that ended a moment ago, kept while they light their tiles: fed the final rows that
 * arrive (`LiveChange.ended`) and the server's time. A row whose movement stopped `MOTION_LIT_US` ago or longer (an
 * old row read again after a reconnect) is not kept.
 */
export class RecentMotion {
  private readonly byId = new Map<string, IncidentItem>();
  private items: ReadonlyMap<string, IncidentItem> = new Map();

  /** Keeps the plain motion among `ended` that still lights. True when one was added. */
  add(ended: Iterable<IncidentItem>, nowUs: number): boolean {
    let added = false;
    for (const item of ended) {
      if (item.kind !== 'motion' || !lit(item, nowUs) || this.byId.get(item.id) === item) continue;
      this.byId.set(item.id, item);
      added = true;
    }
    if (added) this.items = new Map(this.byId);
    return added;
  }

  /** Lets go of what no longer lights. True when one was let go. */
  expire(nowUs: number): boolean {
    let gone = false;
    for (const [id, item] of this.byId) {
      if (lit(item, nowUs)) continue;
      this.byId.delete(id);
      gone = true;
    }
    if (gone) this.items = new Map(this.byId);
    return gone;
  }

  /** What lights now, by incident ID (a new map only after a change). */
  get current(): ReadonlyMap<string, IncidentItem> {
    return this.items;
  }

  /** The server time at which the next one stops lighting, or null when none is kept. */
  nextExpiryUs(): number | null {
    let next: number | null = null;
    for (const item of this.byId.values()) {
      const at = item.activity_end_us + MOTION_LIT_US;
      if (next === null || at < next) next = at;
    }
    return next;
  }

  clear(): void {
    if (this.byId.size === 0) return;
    this.byId.clear();
    this.items = new Map();
  }
}

/**
 * The sign-in's one RecentMotion, fed every final row its LiveIncidents passes on, whatever the
 * Viewing switch says: the screen draws from it only with the switch on, and lets go what its expiry passed. It lives
 * as long as the sign-in's events (`own`), so a screen drawn again (another camera list, `/info` read again when the
 * page becomes visible, the switch turned) and a reset the mirror resumes from keep it; a reset that threw the
 * mirror's entries away clears it, and a sign-out or a new sign-in makes a new one.
 */
export function recentMotionFor(
  events: { readonly live: LiveIncidents; own<T extends { dispose(): void }>(thing: T): T },
  nowUs: () => number,
): RecentMotion {
  let recent = bySignIn.get(events.live);
  if (!recent) {
    recent = events.own(new SignInMotion(events.live, nowUs));
    bySignIn.set(events.live, recent);
  }
  return recent;
}

const bySignIn = new WeakMap<LiveIncidents, SignInMotion>();

class SignInMotion extends RecentMotion {
  private readonly stop: () => void;

  constructor(live: LiveIncidents, nowUs: () => number) {
    super();
    // Watchers run before subscribers, and this subscriber before any screen's: the final rows that arrive are kept,
    // and a discarded mirror let go, before a tile is read.
    const unwatch = live.watch((change) => {
      if (change.availability && !live.isAvailable) this.clear();
      // What no longer lights is let go here too, so nothing gathers while no screen draws from it.
      const now = nowUs();
      this.expire(now);
      this.add(change.ended, now);
    });
    const unsubscribe = live.subscribe(() => {
      if (!live.known) this.clear();
    });
    this.stop = () => {
      unwatch();
      unsubscribe();
    };
  }

  dispose(): void {
    this.stop();
    this.clear();
  }
}

const lit = (item: IncidentItem, nowUs: number) => item.activity_end_us + MOTION_LIT_US > nowUs;

const MOTION: TileActivity = Object.freeze({ cls: 'motion', label: 'Motion' });

/** Code → name from `/info.classes`, for species and other class names. */
export function classNames(classes: readonly TrackClass[] | null | undefined): ReadonlyMap<number, string> {
  return new Map((classes ?? []).map((entry) => [entry.code, entry.name]));
}

/**
 * The activity for one camera's incidents, or null when none is an object incident (kind `object`). Plain motion
 * (kind `motion`, open or ended a moment ago) lights a tile only with `options.plainMotion` (Viewing's switch, off by
 * default: it is quiet), and then only when no object incident is open on the camera: an object always wins. A kind this client does not
 * know lights nothing. With several classes seen at once, across one incident or several, the tile speaks for the
 * most important: a person before a vehicle before an animal before anything else, the order marks and rows use, so
 * the colour does not depend on which incident opened first.
 */
export function tileActivity(
  open: Iterable<Pick<IncidentItem, 'kind' | 'classes'>>,
  parents: ClassParents,
  names?: ReadonlyMap<number, string>,
  options: ActivityOptions = {},
): TileActivity | null {
  let any = false;
  let motion = false;
  const classes: number[] = [];
  for (const item of open) {
    // The kind is an open string in the API: a kind this client does not know (a future doorbell press) is not lit.
    if (item.kind === 'motion') motion = true;
    if (item.kind !== 'object') continue;
    any = true;
    classes.push(...item.classes);
  }
  if (!any) return motion && options.plainMotion ? MOTION : null;
  // One object incident standing for them all: what was seen, whichever incident saw it.
  const seen = { kind: 'object', classes };
  const cls = primaryEventClass(seen, parents, names) as PrimaryEventClass | 'unknown';
  return { cls, label: primaryClassLabel(seen, parents, names, cls) };
}

/** Whether two activities show the same thing. */
export function sameActivity(a: TileActivity | null | undefined, b: TileActivity | null | undefined): boolean {
  return a === b || (!!a && !!b && a.cls === b.cls && a.label === b.label);
}

/**
 * Each shown camera's activity, for cameras `shown` only: an incident for a camera without a tile (retired, not
 * granted, not yet in the catalog) is left out. A camera with nothing seen has no entry.
 */
export function activityByCamera(
  open: ReadonlyMap<string, Pick<IncidentItem, 'camera_id' | 'kind' | 'classes'>>,
  shown: ReadonlySet<string>,
  parents: ClassParents,
  names?: ReadonlyMap<number, string>,
  options: ActivityOptions = {},
): ReadonlyMap<string, TileActivity> {
  const byCamera = new Map<string, Pick<IncidentItem, 'kind' | 'classes'>[]>();
  const recent = options.plainMotion && options.recentMotion ? options.recentMotion : [];
  for (const item of [...open.values(), ...recent]) {
    if (!shown.has(item.camera_id)) continue;
    let list = byCamera.get(item.camera_id);
    if (!list) byCamera.set(item.camera_id, list = []);
    list.push(item);
  }
  const out = new Map<string, TileActivity>();
  for (const [camera, items] of byCamera) {
    const activity = tileActivity(items, parents, names, options);
    if (activity) out.set(camera, activity);
  }
  return out;
}

/** What the grid reads of a sign-in's live incidents. */
export type LiveSource = {
  readonly open: ReadonlyMap<string, IncidentItem>;
  readonly parents: ClassParents;
  /** False from a reset that discarded the mirror until its new snapshot: no tile shows activity then. */
  readonly known: boolean;
};

const NONE: ReadonlyMap<string, TileActivity> = new Map();

/**
 * Each shown camera's activity from the live incidents, as the grid shows it: none while they are not known (after a
 * reset that discarded the mirror, until its new snapshot), since what was open then may have ended meanwhile.
 */
export function liveActivity(
  live: LiveSource, shown: ReadonlySet<string>, names?: ReadonlyMap<number, string>, options: ActivityOptions = {},
): ReadonlyMap<string, TileActivity> {
  if (!live.known) return NONE;
  return activityByCamera(live.open, shown, live.parents, names, options);
}

/** Whether two maps from `activityByCamera` show the same thing on every tile: the grid keeps the old one if so. */
export function sameActivities(a: ReadonlyMap<string, TileActivity>, b: ReadonlyMap<string, TileActivity>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const [camera, activity] of a) if (!sameActivity(activity, b.get(camera))) return false;
  return true;
}

/** The chip's word on a tile this wide (CSS px), or null for the dot alone (below 220 px). */
export function activityWords(activity: TileActivity, tileWidth: number): string | null {
  return tileWidth >= ACTIVITY_WORDS_MIN_WIDTH ? activity.label : null;
}

/** What a screen reader hears after the tile's name and state, at every width: the class of an event going on. */
export function activitySpoken(activity: TileActivity): string {
  return activity.cls === 'motion' ? 'Motion now' : `${activity.label} event now`;
}
