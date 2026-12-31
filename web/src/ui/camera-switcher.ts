// The camera switcher on the camera screen ("Switching camera"), as plain functions and two small
// classes, so it is tested without a browser: the list's rows (the camera list's order of camera-list.ts: the grid's
// cameras, then the Hidden ones; each camera's state as its tile says it, the class of an event going on), the filter,
// the list's keys, the previous and next camera for a swipe, how a
// sideways swipe is told from anything else, and the address a switch goes to with the mode it carries (live stays
// live; away from live, the same time where the other camera has footage then).
import type { Health, StreamFootage } from '../lib/sw/api';
import type { CatalogCamera } from './cameras';
import type { Recording } from './camera-dock';
import { listNumberKey, listOrder, type CameraLists } from './camera-list';
import { formatRoute, isValidSegment, type CameraQuery } from './router';
import { activitySpoken, type TileActivity } from './tile-activity';
import { tileState, type Tone } from './tile-state';
import { coverageAtTime, coverageInRange, type CoverageHistory } from './timeline/coverage';

/** The filter field shows from this many cameras up: below it the whole list is read at a glance (and fits a phone). */
export const FILTER_FROM = 8;

export function showsFilter(count: number): boolean {
  return count >= FILTER_FROM;
}

/**
 * Whether there is another camera to switch to, counting the Hidden ones. Without one there is no switcher: the name is
 * plain text and C does nothing.
 */
export function canSwitch(lists: CameraLists, current: string): boolean {
  return listOrder(lists).some((id) => id !== current);
}

export type RowTone = Tone | 'recorded';

export type SwitcherRow = {
  readonly id: string;
  readonly name: string;
  /** The number key that opens it (1–9, 0 for the tenth), as on its grid tile; null past the tenth and for a Hidden camera. */
  readonly key: string | null;
  /** In the grid, or Hidden from it (listed after the grid's cameras, under their own heading). */
  readonly group: 'grid' | 'hidden';
  /** The camera on screen. */
  readonly current: boolean;
  readonly tone: RowTone;
  readonly pulse: boolean;
  /** The state in a word or two (Live, Offline, Connecting, Stalled 8s, Recordings only); empty for none. */
  readonly words: string;
  /** The class of an event going on, as its grid tile shows it; null for none. */
  readonly activity: TileActivity | null;
  /** The whole row as a screen reader hears it. */
  readonly spoken: string;
};

export type RowsInput = {
  /** The camera list (`cameraLists`): the grid's cameras in its order, then the Hidden ones. */
  readonly lists: CameraLists;
  readonly cameras: readonly CatalogCamera[];
  /** The camera on screen. */
  readonly current: string;
  /** Health by camera, or null while signed out (nothing is known then, and nothing is said). */
  readonly health: ReadonlyMap<string, Health> | null;
  /** Now, in milliseconds since the epoch. */
  readonly now: number;
  readonly timeZone: string;
  /** The server's clock minus this device's, in milliseconds, for health times. 0 if absent. */
  readonly offsetMs?: number;
  /** The class of an event going on, by camera (empty with the tiles' activity setting off). */
  readonly activity: ReadonlyMap<string, TileActivity>;
  /** Cameras this person may play back but not watch live (`liveDeniedFor`). */
  readonly liveDenied: ReadonlySet<string>;
};

/**
 * The list's rows: every camera of the grid in its order, then the Hidden cameras (the catalog the server gives holds
 * only the cameras this person may see; Disabled cameras are in neither group), each with the same state and class chip
 * as its tile would have.
 */
export function switcherRows(input: RowsInput): SwitcherRow[] {
  const byId = new Map(input.cameras.map((camera) => [camera.id, camera]));
  const rows: SwitcherRow[] = [];
  const listed = [
    ...input.lists.grid.map((id) => ({ id, group: 'grid' as const })),
    ...input.lists.hidden.map((id) => ({ id, group: 'hidden' as const })),
  ];
  for (const { id, group } of listed) {
    const camera = byId.get(id);
    if (!camera || camera.state === 'disabled') continue;
    const current = id === input.current;
    let tone: RowTone = 'off', pulse = false, words = '', said = '';
    if (input.health !== null) {
      if (input.liveDenied.has(id)) {
        tone = 'recorded';
        words = said = 'Recordings only';
      } else {
        const state = tileState({ health: input.health.get(id), now: input.now, timeZone: input.timeZone, offsetMs: input.offsetMs });
        tone = state.tone;
        pulse = state.pulse;
        words = state.chip ?? (state.tone === 'live' ? 'Live' : '');
        said = state.spoken;
      }
    }
    const activity = input.activity.get(id) ?? null;
    const spoken = [camera.name, said, activity ? activitySpoken(activity) : '', group === 'hidden' ? 'hidden from the grid' : '', current ? 'on screen' : ''].filter(Boolean).join(', ');
    rows.push({ id, name: camera.name, key: listNumberKey(input.lists, id), group, current, tone, pulse, words, activity, spoken });
  }
  return rows;
}

/** The cameras of a viewer's grants with playback but not live; none for an admin, who may do everything. */
export function liveDeniedFor(session: { readonly role: string; readonly grants: readonly { readonly camera_id: string; readonly live: boolean; readonly playback: boolean }[] } | null): ReadonlySet<string> {
  if (!session || session.role === 'admin') return new Set();
  return new Set(session.grants.filter((grant) => grant.playback && !grant.live).map((grant) => grant.camera_id));
}

const fold = (text: string) => text.normalize('NFD').replace(/\p{M}/gu, '').toLocaleLowerCase();

/** The rows whose name holds every word typed, in any case and without accents, in the list's order. */
export function filterRows(rows: readonly SwitcherRow[], text: string): SwitcherRow[] {
  const words = fold(text).split(/\s+/).filter(Boolean);
  if (!words.length) return [...rows];
  return rows.filter((row) => {
    const name = fold(row.name);
    return words.every((word) => name.includes(word));
  });
}

/**
 * Where the highlight goes when the rows change under an open list (a camera hidden, disabled or removed meanwhile):
 * on the same camera while it is still listed, else on the row now at its place (the last one if the list got
 * shorter); -1 for an empty list.
 */
export function keptHighlight(before: readonly { readonly id: string }[], at: number, after: readonly { readonly id: string }[]): number {
  if (!after.length) return -1;
  const id = before[at]?.id;
  const same = id === undefined ? -1 : after.findIndex((row) => row.id === id);
  if (same !== -1) return same;
  return Math.min(Math.max(0, at), after.length - 1);
}

/** Where the list's highlight goes for a key: ↓ ↑ one row (stopping at the ends), Home and End; null for other keys. */
export function highlightAfter(key: string, at: number, count: number): number | null {
  if (count <= 0) return key === 'ArrowDown' || key === 'ArrowUp' || key === 'Home' || key === 'End' ? -1 : null;
  switch (key) {
    case 'ArrowDown': return Math.min(count - 1, Math.max(0, at + 1));
    case 'ArrowUp': return Math.max(0, at - 1);
    case 'Home': return 0;
    case 'End': return count - 1;
    default: return null;
  }
}

/**
 * The previous (-1) or next (1) camera in the camera list's order (`listOrder`), round from the last to the first: cameras are a set to go
 * round, not a line with ends, and with two cameras a swipe either way goes to the other. Null with one camera.
 */
export function neighbour(order: readonly string[], current: string, step: 1 | -1): string | null {
  const at = order.indexOf(current);
  if (at === -1 || order.length < 2) return null;
  return order[(at + step + order.length) % order.length];
}

/** What the screen is showing, for a switch to carry. */
export type SwitchMode = {
  /** The timeline is up, and the events are shown: each stays as it is. */
  readonly panelUp: boolean;
  readonly eventsUp: boolean;
  /** Away from live: the time of the picture on screen and whether it plays; null while live. */
  readonly recorded: { readonly timeUs: number; readonly playing: boolean } | null;
};

/**
 * The camera's footage reaches `timeUs`, as its footage entry says: from its oldest footage to the end of its last
 * run, or to now while it records. A gap inside that is not known without asking for the camera's coverage; the screen
 * then says so at that time, with the next footage. A server that publishes no footage entries is taken at its word
 * when the screen asks.
 */
export function footageCovers(recording: Recording, timeUs: number, nowUs: number): boolean {
  if (recording.kind === 'unknown') return true;
  if (recording.kind === 'none') return false;
  return streamCovers(recording.footage.main, timeUs, nowUs) || streamCovers(recording.footage.sub, timeUs, nowUs);
}

function streamCovers(stream: StreamFootage | null | undefined, timeUs: number, nowUs: number): boolean {
  if (!stream || timeUs < stream.earliest_us) return false;
  const end = stream.recording_since_us != null ? nowUs : stream.last_end_us ?? null;
  return end !== null && timeUs <= end;
}

/**
 * Whether `stream`'s footage reaches `timeUs`, from the footage known (its earliest to its last end, or now while it
 * records). Not known yet: the sub stream's is taken to (the preview card's lane), the main stream's not.
 */
export function streamFootageCovers(recording: Recording, stream: 'main' | 'sub', timeUs: number, nowUs: number): boolean {
  if (recording.kind === 'unknown') return stream === 'sub';
  if (recording.kind === 'none') return false;
  return streamCovers(recording.footage[stream], timeUs, nowUs);
}

/**
 * The stream a recorded lane opened at `timeUs` plays: when loaded coverage classifies `timeUs`, sub for `sub-only`
 * and main for main's footage or a known gap on both streams. While coverage says nothing about `timeUs` (still
 * loading, or never asked for because the timeline has not been opened), main when its footage reaches that time, else
 * sub when the sub stream's does (a camera recording its sub stream alone, or one whose main began later), else main,
 * as when nothing is known.
 */
export function recordedStreamAt(recording: Recording, timeUs: number, nowUs: number, coverage?: CoverageHistory): 'main' | 'sub' {
  if (coverage) {
    const point = coverageAtTime(coverageInRange(coverage, nowUs, timeUs, timeUs), timeUs);
    if (point.kind === 'sub-only') return 'sub';
    if (point.kind === 'recorded' || point.kind === 'gap') return 'main';
  }
  if (recording.kind !== 'entry') return 'main';
  if (streamCovers(recording.footage.main, timeUs, nowUs)) return 'main';
  return streamCovers(recording.footage.sub, timeUs, nowUs) ? 'sub' : 'main';
}

/** Main footage ending less than this long after a clip's start (with sub covering) plays SD up front. */
export const LATE_MAIN_US = 1_000_000;

/**
 * True when loaded coverage shows a main run containing `timeUs` whose real end (strictly before `nowUs` and not
 * clipped at the loaded window's edge) is less than `maxRemainingUs` after `timeUs`, AND a sub run contains `timeUs`.
 * Used before asking main for a clip start so short tail runs start directly on SD without misreading unloaded days.
 */
export function clipHasShortMainWithSub(
  coverage: CoverageHistory | undefined,
  timeUs: number,
  nowUs: number,
  maxRemainingUs: number,
): boolean {
  if (!coverage) return false;
  const prepared = coverageInRange(coverage, nowUs, timeUs, timeUs);
  const win = prepared.loadedWindows.find((w) => w.startUs <= timeUs && timeUs < w.endUs);
  if (!win) return false;
  const mainRun = prepared.main.find((r) => r.startUs <= timeUs && timeUs < r.endUs);
  if (!mainRun || mainRun.endUs >= nowUs || mainRun.endUs >= win.endUs) return false;
  if (mainRun.endUs - timeUs >= maxRemainingUs) return false;
  const { subRaw, subSinceUs } = coverage.data;
  return (subSinceUs !== null && subSinceUs <= timeUs && timeUs < nowUs)
    || subRaw.some((r) => r.start_us <= timeUs && timeUs < Math.min(r.end_us, nowUs));
}

/**
 * Where a switch to camera `id` goes, at the same mode: the timeline and the events up or down as each is; live stays live; away from live,
 * the same time (`t`) when that camera's footage reaches it, else live. Never this camera's event (`ev`). `at` is the
 * time opened at, and whether it plays, or null for live. Null for an ID no address takes.
 */
export function switchTarget(id: string, mode: SwitchMode, recording: Recording, nowUs: number): { address: string; at: { timeUs: number; playing: boolean } | null } | null {
  if (!isValidSegment(id)) return null;
  const recorded = mode.recorded;
  const at = recorded && footageCovers(recording, recorded.timeUs, nowUs) ? { timeUs: Math.round(recorded.timeUs), playing: recorded.playing } : null;
  const query: CameraQuery = {};
  if (at) query.t = at.timeUs;
  if (mode.panelUp) query.panel = true;
  if (mode.eventsUp) query.events = true;
  return { address: formatRoute({ screen: 'camera', id, query }), at };
}

// Whether the picture was playing, handed from the screen that switches to the one it opens: in memory only, so a
// reload or a shared link with `t` opens paused there.
let handed: { cameraId: string; timeUs: number; playing: boolean } | null = null;

/** The screen switching to `cameraId` at `timeUs` says whether it was playing. */
export function handOver(cameraId: string, timeUs: number, playing: boolean) {
  handed = { cameraId, timeUs, playing };
}

/** The screen opened at `timeUs` asks whether to play: once, and only for the camera and time handed over. */
export function takeHandover(cameraId: string, timeUs: number): boolean {
  const was = handed;
  handed = null;
  return was !== null && was.cameraId === cameraId && was.timeUs === timeUs && was.playing;
}

/** A swipe is at least this far sideways (CSS px), as the events browser's day strip takes one. */
export const SWIPE_MIN_PX = 60;
/** And let go within this long: a slow drag is someone reading, not flicking to the next camera. */
export const SWIPE_MAX_MS = 800;

export type SwipePointer = { readonly id: number; readonly x: number; readonly y: number; readonly t: number };

/**
 * Tells a sideways swipe with one finger on the picture: at least `SWIPE_MIN_PX` across, at least twice as far across
 * as down, let go within `SWIPE_MAX_MS`. A second finger anywhere on the page (`touched`), a pinch, or a cancel makes
 * it none. The screen gives it only the primary touch (the first finger down, so never one joining a finger held
 * elsewhere), starting on the picture at 1× and never on a control: a zoomed picture moves under one finger instead.
 */
export class SwipeWatch {
  private press: SwipePointer | null = null;
  private spoiled = false;

  down(p: SwipePointer): void {
    if (this.press) {
      this.spoiled = true;
      return;
    }
    this.press = p;
    this.spoiled = false;
  }

  /** A finger touched the page anywhere (on the picture or off it): any finger but the swipe's own makes it none. */
  touched(id: number): void {
    if (this.press && this.press.id !== id) this.spoiled = true;
  }

  /** The finger let go: 1 for the next camera (a swipe to the left), -1 for the previous one, null for no swipe. */
  up(p: SwipePointer): 1 | -1 | null {
    const press = this.press;
    if (!press || press.id !== p.id) return null;
    this.press = null;
    const spoiled = this.spoiled;
    this.spoiled = false;
    if (spoiled || p.t - press.t > SWIPE_MAX_MS) return null;
    const dx = p.x - press.x, dy = p.y - press.y;
    if (Math.abs(dx) < SWIPE_MIN_PX || Math.abs(dx) < 2 * Math.abs(dy)) return null;
    return dx < 0 ? 1 : -1;
  }

  /** The press was cancelled (or `id` absent: any press). */
  cancel(id?: number): void {
    if (id !== undefined && this.press && this.press.id !== id) return;
    this.press = null;
    this.spoiled = false;
  }
}

/** A time named in the address (`t`), kept there while the picture is still where it put it. */
export interface TimePin {
  readonly timeUs: number;
  /** The picture the screen settled on there: undefined until it settles, null when there is none (a gap, before the oldest footage). */
  readonly landed: number | null | undefined;
}

export interface PinView {
  readonly kind: string;
  readonly seekUs: number | null;
  readonly pictureUs: number | null;
  readonly live: boolean;
}

/**
 * The pin after a change on the screen, or null once the person has moved the picture away from the time in the address: playing,
 * a seek to another time, a step (a different picture without a seek) or going live. The screen's own seeks (recovery) are
 * passed as `ownSeekUs`, so they keep it.
 */
export function followPin(pin: TimePin, view: PinView, ownSeekUs: number | null = null): TimePin | null {
  if (view.live || view.kind === 'live' || view.kind === 'playing' || view.kind === 'following') return null;
  // A seek to the time itself, or one the screen made on its own (`ownSeekUs`: recovery after signing in again, to the
  // picture that was on screen), keeps the time as it is and learns afresh where it lands.
  if (view.seekUs !== null) {
    return view.seekUs === pin.timeUs || view.seekUs === ownSeekUs ? { timeUs: pin.timeUs, landed: undefined } : null;
  }
  const landed = view.pictureUs;
  if (pin.landed === undefined) return { timeUs: pin.timeUs, landed };
  return landed === pin.landed ? pin : null;
}
