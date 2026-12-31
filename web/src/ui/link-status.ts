// The link to the server as every screen shows it, from the session's `connection`: connected; reconnecting while the event socket is down and the server
// may still be there (a pill and a thin amber line, pictures held, no banner); out of reach once the session has found
// the server is not there: `/info` gave no answer and no media socket is open. Then the banner with
// its countdown and Retry now, the pill "Offline", the tiles' last pictures dimmed with their age. Plain TypeScript, so
// the rules are tested without a page.
import { readable, type Readable } from 'svelte/store';
import type { Connection } from './session';
import { formatClock, formatDuration, nextDurationChange, nextMidnight, type TileState } from './tile-state';

/** How long the event socket is down before the session asks whether the server is there: brief drops say nothing more. */
export const OFFLINE_AFTER_MS = 3_000;

export type LinkKind = 'connected' | 'reconnecting' | 'offline';
type LinkStatus = { readonly kind: LinkKind };

export function linkStatus(connection: Connection): LinkStatus {
  if (!connection.down) return { kind: 'connected' };
  return { kind: connection.unreachable ? 'offline' : 'reconnecting' };
}

export const NOT_REACHED = 'Can’t reach the server.';

/** The banner's words: "Can’t reach the server." and "Trying again in 4 s.", or "Trying again…" while it tries. */
export function offlineWords(retryAt: number | null, now: number): { readonly headline: string; readonly retry: string } {
  const seconds = retryAt === null ? 0 : Math.ceil((retryAt - now) / 1000);
  return { headline: NOT_REACHED, retry: seconds > 0 ? `Trying again in ${seconds} s.` : 'Trying again…' };
}

type StaleInput = {
  /** When the link went down, on this device's clock. */
  readonly linkDownAt: number;
  /** When this tile last drew a picture, on this device's clock; null if it drew none (or it is not known). */
  readonly lastPictureAt: number | null;
  readonly now: number;
  /** The recorder's time zone, for "No picture since 11:31". */
  readonly timeZone: string;
  /** The server's clock minus this device's, in milliseconds: a clock time is the server's. 0 if absent. */
  readonly offsetMs?: number;
};

/**
 * A grid tile while the server is out of reach: what health said is no longer known, so no dot colour and no chip;
 * the last picture stays, dimmed and grey (the tile's `stale` look), and the words give the age of the last picture
 * that tile drew itself. A tile that drew none says since when, from when the link went down.
 */
export function staleTileState({ linkDownAt, lastPictureAt, now, timeZone, offsetMs = 0 }: StaleInput): TileState {
  if (lastPictureAt === null) {
    const detail = `No picture since ${formatClock(linkDownAt + offsetMs, now + offsetMs, timeZone)}`;
    return {
      tone: 'off', pulse: false, chip: null, detail, more: null, spoken: `${NOT_REACHED} ${detail}`,
      changesAt: nextMidnight(now + offsetMs, timeZone) - offsetMs, awaitsPicture: false,
    };
  }
  const detail = `Last picture ${formatDuration(now - lastPictureAt)} ago`;
  return {
    tone: 'off', pulse: false, chip: null, detail, more: null, spoken: `${NOT_REACHED} ${detail}`,
    changesAt: nextDurationChange(lastPictureAt, now), awaitsPicture: false,
  };
}

/** `linkStatus` of `connection`, a new value only when the kind changes. */
export function watchLink(connection: Readable<Connection>): Readable<LinkStatus> {
  return readable<LinkStatus>({ kind: 'connected' }, (set) => {
    let shown: LinkKind | null = null;
    return connection.subscribe((value) => {
      const next = linkStatus(value);
      if (next.kind !== shown) {
        shown = next.kind;
        set(next);
      }
    });
  });
}

const COUNTS = ['No', 'One', 'Two', 'Three', 'Four', 'Five', 'Six', 'Seven', 'Eight', 'Nine', 'Ten'];

/**
 * What a window waiting for a media slot says ("Too many windows"), for the server's limit of
 * windows (`/info.limits.media_instances_per_credential`; four from a server that does not say).
 */
export function tooManyWindowsWords(limit: number | null | undefined): string {
  const count = limit ?? 4;
  const number = COUNTS[count] ?? String(count);
  return `${number} ${count === 1 ? 'window is' : 'windows are'} already streaming. Close one, or wait: this window takes over when a slot frees.`;
}
