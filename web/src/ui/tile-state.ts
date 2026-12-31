// A grid tile's state in words, from the health the mirror gives: the dot's colour, the chip's words, the sentence
// under the name, what a screen reader hears, and when the words next change on their own (a duration counting up).
import type { Health, StreamHealth, StreamState } from '../lib/sw/api';
import { clockText } from './time-format';

/** The dot's colour: green, amber, red, or grey for a camera turned off. */
export type Tone = 'live' | 'slow' | 'bad' | 'off';

export type TileState = {
  readonly tone: Tone;
  /** The dot pulses while connecting. */
  readonly pulse: boolean;
  /** The chip's words beside the dot; below 220 px of tile width only the dot stays. Null: a dot alone. */
  readonly chip: string | null;
  /** The sentence under the name, kept at every width. */
  readonly detail: string | null;
  /** The rest of that sentence, left out below 220 px (" · last 11:31"). */
  readonly more: string | null;
  /** Everything above as one phrase for a screen reader, at every width. */
  readonly spoken: string;
  /** When the words next change with no new health (milliseconds since the epoch), or null if they never do. */
  readonly changesAt: number | null;
  /**
   * A picture may still come: the first-load sheen runs. False for a camera turned off and for a steady failure (a
   * rejected password, a refused connection, an unsupported stream), where none will until something is changed.
   */
  readonly awaitsPicture: boolean;
};

/** From this width a tile has room at once for the age of a saved picture; a narrower one gives it when live video keeps it waiting. */
export const DETAIL_WIDTH_PX = 240;

type TileInput = {
  readonly health: Health | undefined;
  /** Now, in milliseconds since the epoch, on this device's clock (what `changesAt` is on too). */
  readonly now: number;
  /** The recorder's time zone (`/info`), for "last 11:31". */
  readonly timeZone: string;
  /**
   * The server's clock minus this device's, in milliseconds (the session's estimate from `/info`). Health times are
   * the server's: they are read with it, never against this device's clock alone. 0 if absent.
   */
  readonly offsetMs?: number;
  /**
   * When this view last drew a picture of the camera (milliseconds since the epoch, this device's clock): an offline
   * camera's words give the age of the picture the view shows. Null or absent: the server's last
   * picture. Never part of deciding whether the camera is offline, which health alone decides, the same in every view.
   */
  readonly drawnAt?: number | null;
};

/** An offline stream's reason (`offline_reason`) in words: a tile's short form and the camera view's sentence. */
const OFFLINE_REASONS: Record<string, { readonly short: string; readonly sentence: string }> = {
  unreachable: { short: 'Can’t reach the camera', sentence: 'The camera can’t be reached.' },
  refused: { short: 'Connection refused', sentence: 'The camera refused the connection.' },
  timed_out: { short: 'Not answering', sentence: 'The camera isn’t answering.' },
  dropped: { short: 'Connection dropped', sentence: 'The camera closed the connection.' },
};

/** The words for an offline stream's reason, or null for none or one this client does not know (an open string). */
function offlineReason(stream: StreamHealth): { readonly short: string; readonly sentence: string } | null {
  const reason = stream.offline_reason;
  return reason && Object.hasOwn(OFFLINE_REASONS, reason) ? OFFLINE_REASONS[reason] : null;
}

/** After this long connecting, the tile says "Still connecting…". */
const STILL_CONNECTING_MS = 10_000;

/**
 * Which stream speaks first: one playing or about to (live, stalled, connecting), then a steady failure with a reason
 * the owner can act on, then plain offline, then a stream turned off.
 */
const RANK: Record<StreamState, number> = {
  live: 0, stalled: 1, connecting: 2, refused: 3, auth_failed: 4, unsupported: 5, offline: 6, disabled: 7,
};

/**
 * The stream a tile speaks for. While either stream is live, stalled or connecting, the better of the two, so a tile
 * with any picture to show is not called offline. Otherwise a rejected password, a refused connection or an
 * unsupported stream before plain offline; when both are offline, the one with the more recent picture. Main on a tie.
 */
export function streamFor(health: Health): StreamHealth {
  const { main, sub } = health.streams;
  const a = RANK[main.state] ?? 99, b = RANK[sub.state] ?? 99;
  if (a === RANK.offline && b === RANK.offline) return (sub.last_picture_us ?? -Infinity) > (main.last_picture_us ?? -Infinity) ? sub : main;
  return b < a ? sub : main;
}

/** A duration as the grid writes it: 8s, 12m 5s, 3h 5m, 2d 3h. */
export function formatDuration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return s % 60 ? `${m}m ${s % 60}s` : `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 ? `${h}h ${m % 60}m` : `${h}h`;
  const d = Math.floor(h / 24);
  return h % 24 ? `${d}d ${h % 24}h` : `${d}d`;
}

/** When `formatDuration` of a duration that started at `start` next changes, seen at `now`. */
export function nextDurationChange(start: number, now: number): number {
  const elapsed = Math.max(0, now - start);
  const step = elapsed < 3_600_000 ? 1_000 : elapsed < 86_400_000 ? 60_000 : 3_600_000;
  return start + (Math.floor(elapsed / step) + 1) * step;
}

type Formatters = { day: Intl.DateTimeFormat; year: Intl.DateTimeFormat; parts: Intl.DateTimeFormat };
const formatters = new Map<string, Formatters>();
function formattersFor(timeZone: string): Formatters {
  let found = formatters.get(timeZone);
  if (!found) {
    const make = (zone: string): Formatters => ({
      day: new Intl.DateTimeFormat('en-GB', { timeZone: zone, day: 'numeric', month: 'short' }),
      year: new Intl.DateTimeFormat('en-GB', { timeZone: zone, day: 'numeric', month: 'short', year: 'numeric' }),
      parts: new Intl.DateTimeFormat('en-US', {
        timeZone: zone, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric', hourCycle: 'h23',
      }),
    });
    try { found = make(timeZone); } catch { found = make('UTC'); }
    formatters.set(timeZone, found);
  }
  return found;
}

/** The wall clock in the zone at `ms`, as if it were UTC: year, month, day, hours, minutes, seconds. */
function wallClock(ms: number, timeZone: string): number {
  const values: Record<string, number> = {};
  for (const part of formattersFor(timeZone).parts.formatToParts(ms)) if (part.type !== 'literal') values[part.type] = Number(part.value);
  return Date.UTC(values.year, values.month - 1, values.day, values.hour, values.minute, values.second);
}

/** The calendar day in the zone at `ms`, as the UTC midnight of that date. */
function dayOf(ms: number, timeZone: string): number {
  return Math.floor(wallClock(ms, timeZone) / 86_400_000) * 86_400_000;
}

/** The next midnight in the recorder's zone after `now`: when "today" becomes another day. */
export function nextMidnight(now: number, timeZone: string): number {
  const midnight = dayOf(now, timeZone) + 86_400_000;
  // The zone's offset at midnight, which may differ from now's across a clock change.
  const guess = midnight - (wallClock(now, timeZone) - Math.floor(now / 1000) * 1000);
  const exact = midnight - (wallClock(guess, timeZone) - Math.floor(guess / 1000) * 1000);
  return exact > now ? exact : guess > now ? guess : now + 3_600_000;
}

/**
 * A time of day in the recorder's zone (UTC when it isn't known), in the server's time format ("11:31"), with the day first when it is not today's ("12 Dec
 * 11:31") and the year too when it is not this year's ("13 Dec 2025 11:31"). Today is the same year, month and day.
 */
export function formatClock(ms: number, now: number, timeZone: string): string {
  const { day, year } = formattersFor(timeZone);
  const wall = new Date(wallClock(ms, timeZone));
  const time = clockText(wall.getUTCHours(), wall.getUTCMinutes());
  const then = dayOf(ms, timeZone);
  const today = dayOf(now, timeZone);
  if (then === today) return time;
  const sameYear = new Date(then).getUTCFullYear() === new Date(today).getUTCFullYear();
  return `${(sameYear ? day : year).format(ms)} ${time}`;
}

const STEADY: Record<'auth_failed' | 'refused' | 'unsupported', string> = {
  auth_failed: 'Camera password rejected',
  refused: 'Camera refused the connection',
  unsupported: 'Camera stream not supported',
};

/**
 * An offline stream's tile: its last picture (`last`: the one the view drew, else the server's; `since` when there is
 * none) and how long ago, on this device's clock, the clock of it on the server's.
 */
function offlineTile(last: number | null, since: number, now: number, offsetMs: number, timeZone: string, reason: string | null): TileState {
  const from = last ?? since;
  const duration = formatDuration(now - from);
  const clock = formatClock(from + offsetMs, now + offsetMs, timeZone);
  const detail = last === null ? `Offline for ${duration}` : `No picture for ${duration}`;
  const more = (last === null ? ` · since ${clock}` : ` · last ${clock}`) + (reason ? ` · ${reason}` : '');
  return {
    tone: 'bad', pulse: false, chip: 'Offline', detail, more,
    spoken: `Offline. ${detail}, ${last === null ? 'since' : 'last'} ${clock}${reason ? `. ${reason}` : ''}`,
    // The clock gains its date (or its year) at midnight, however slowly the duration is counting by then.
    changesAt: Math.min(nextDurationChange(from, now), nextMidnight(now + offsetMs, timeZone) - offsetMs),
    awaitsPicture: true,
  };
}

/** The tile's state for a camera with this catalog entry and health, now. */
export function tileState({ health, now, timeZone, offsetMs = 0, drawnAt = null }: TileInput): TileState {
  // No health yet: nothing is known, so nothing is said. (A Disabled camera has no tile, so no
  // tile ever says "Off".)
  if (!health) return { tone: 'off', pulse: false, chip: null, detail: null, more: null, spoken: 'No state yet', changesAt: null, awaitsPicture: true };
  const stream = streamFor(health);
  // Health times on this device's clock.
  const since = stream.since_us / 1000 - offsetMs;
  const last = stream.last_picture_us == null ? null : stream.last_picture_us / 1000 - offsetMs;
  // The picture an offline tile's words are about: the one this view drew, if it drew one.
  const shown = drawnAt ?? last;
  switch (stream.state) {
    case 'live':
      return { tone: 'live', pulse: false, chip: null, detail: null, more: null, spoken: 'Live', changesAt: null, awaitsPicture: true };
    case 'connecting': {
      const still = now - since >= STILL_CONNECTING_MS;
      return {
        tone: 'slow', pulse: true, chip: 'Connecting', detail: still ? 'Still connecting…' : null, more: null,
        spoken: still ? 'Still connecting' : 'Connecting', changesAt: still ? null : since + STILL_CONNECTING_MS, awaitsPicture: true,
      };
    }
    case 'stalled': {
      // The server says offline itself (`offline`): however long, a stall is a stall.
      const duration = formatDuration(now - since);
      return {
        tone: 'slow', pulse: false, chip: `Stalled ${duration}`, detail: null, more: null,
        spoken: `Stalled for ${duration}`, changesAt: nextDurationChange(since, now), awaitsPicture: true,
      };
    }
    case 'offline':
      return offlineTile(shown, since, now, offsetMs, timeZone, offlineReason(stream)?.short ?? null);
    case 'auth_failed':
    case 'refused':
    case 'unsupported':
      return { tone: 'bad', pulse: false, chip: 'Offline', detail: STEADY[stream.state], more: null, spoken: `Offline. ${STEADY[stream.state]}`, changesAt: null, awaitsPicture: false };
    default:
      // A state this client does not know yet, or `disabled` (published for a Disabled camera, which has no tile and
      // no camera view, for the moment before the screen showing it follows the catalog): say nothing rather than
      // something wrong.
      return { tone: 'off', pulse: false, chip: null, detail: null, more: null, spoken: 'No state yet', changesAt: null, awaitsPicture: true };
  }
}

/** A picture kept from earlier in the page, and one the server has just sent, go this long without words. */
const KEPT_SILENT_MS = 10_000, FETCHED_SILENT_MS = 30_000;
/**
 * How long a tile waits for live video before a narrow one says the age of its picture too, and how long the bar says
 * "Connecting…" as the grid opens: in an ordinary start no words come and go.
 */
export const PATIENCE_MS = 3_000;

/**
 * A live camera's tile while it shows a saved picture: its age, unless that is from a moment ago, so it never passes for
 * live. The apps' `GridTileStatus.waiting` has the same words and times.
 */
export function waitingTile({ atMs, fetched }: { readonly atMs: number; readonly fetched?: boolean }, now: number): TileState {
  const base = { tone: 'live', pulse: false, chip: null, more: null, awaitsPicture: true } as const;
  const silentUntil = atMs + (fetched ? FETCHED_SILENT_MS : KEPT_SILENT_MS);
  if (now < silentUntil) return { ...base, detail: null, spoken: 'Still picture', changesAt: silentUntil };
  const detail = `Last picture ${formatDuration(now - atMs)} ago`;
  return { ...base, detail, spoken: `Connecting. ${detail}`, changesAt: nextDurationChange(atMs, now) };
}

/** The camera screen's words for a state: a headline over the whole picture and the sentence under it. */
type FullStateWords = { readonly headline: string; readonly detail: string | null };

/**
 * The same state as `tileState`, laid out for a full screen, which has room for what a tile cuts: offline says the
 * server is reconnecting and gives the clock of the last picture with its age ("No picture since 11:37 (12m)."),
 * and a stalled camera gets a sentence of its own where a tile has only its chip. Every other state says
 * what the tile says.
 */
export function fullStateWords(input: TileInput): FullStateWords {
  const tile = tileState(input);
  const { health, now, offsetMs = 0, drawnAt = null } = input;
  if (!health) return { headline: 'No state yet', detail: null };
  const stream = streamFor(health);
  const since = stream.since_us / 1000 - offsetMs;
  switch (stream.state) {
    case 'live':
      return { headline: 'Live', detail: null };
    case 'connecting':
      return { headline: 'Connecting', detail: tile.detail ?? 'Connecting…' };
    case 'stalled':
      return { headline: 'Stalled', detail: `No new picture from the camera for ${formatDuration(now - since)}` };
    case 'offline': {
      // "Offline live": the server goes on trying the camera, and the sentence gives the clock first.
      const last = drawnAt ?? (stream.last_picture_us == null ? null : stream.last_picture_us / 1000 - offsetMs);
      const from = last ?? since;
      const when = `${formatClock(from + offsetMs, now + offsetMs, input.timeZone)} (${formatDuration(now - from)}).`;
      // With the server's reason, its sentence after the clock.
      const reason = offlineReason(stream)?.sentence;
      return { headline: 'Offline · reconnecting', detail: (last === null ? `Offline since ${when}` : `No picture since ${when}`) + (reason ? ` ${reason}` : '') };
    }
    case 'auth_failed':
    case 'refused':
    case 'unsupported':
      return { headline: 'Offline', detail: STEADY[stream.state] };
    default:
      return { headline: 'No state yet', detail: null };
  }
}
