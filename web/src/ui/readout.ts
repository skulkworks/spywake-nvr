// The performance readout's figures for one live view, as plain functions: how many pictures it draws a second, how
// many megabits a second it receives, the share of pictures late and the number dropped, from two readings of the
// view's stats a known time apart; and what is on screen (size, codec, main or sub and why) from the newest reading.
// The grid's tiles use them now; the camera screen can use the same ones later.
//
// Where a figure is not known (no second reading, a view just started, a counter that went back because the view was
// replaced, no time between the readings) it is null, and written as "–": never 0 and never a guess.
import type { Codec, Profile } from '../lib/sw/api';
import type { LiveStats } from '../lib/sw/live';
import type { SelectionReason } from '../lib/sw/stream-choice';

/** What the readout writes for a figure that is not known. */
export const UNKNOWN = '–';

/** The parts of a view's stats the readout reads. The counters are cumulative for the life of the view. */
export type Reading = Pick<LiveStats,
  'sampledAtMs' | 'scoredDrawn' | 'unclocked' | 'late' | 'dropped' | 'receivedBytes' | 'codec' | 'width' | 'height' | 'profile' | 'reason'>;

/** Two readings closer than this say nothing: rates over less than half a second jump about. */
export const MIN_INTERVAL_MS = 500;
/** Two readings further apart than this are not compared: the view may have stopped in between (a hidden tab). */
export const MAX_INTERVAL_MS = 10_000;
/** The rates are taken over at most the last five seconds, so a steady stream's figures do not flicker. */
export const WINDOW_MS = 5_000;
/** A view's stats that have not moved on for longer than this, on the page's clock, say nothing of its rates. */
export const STALE_MS = 3_000;
/** The late share stands out (the warning colour) above this, as it is shown: 3% and more. */
export const LATE_WARN_PERCENT = 2;
/** The number dropped stands out above this, over the interval shown: two and more. */
export const DROPPED_WARN = 1;

export type Rates = {
  /** Pictures drawn a second (retained stills left out). */
  fps: number | null;
  /** Megabits of media received a second, for the stream on screen and one being switched to. */
  mbps: number | null;
  /** The share of pictures drawn late, of those that could be judged (drawn with a clock), 0 to 1. */
  late: number | null;
  /** Pictures dropped over the interval. */
  dropped: number | null;
};

const NONE: Rates = { fps: null, mbps: null, late: null, dropped: null };
const COUNTERS = ['scoredDrawn', 'unclocked', 'late', 'dropped', 'receivedBytes'] as const;

/** Whether any counter went back between two readings: they are not of the same view (it was replaced). */
export function countersReset(older: Reading, newer: Reading): boolean {
  return COUNTERS.some((counter) => newer[counter] < older[counter]);
}

/** The rates between two readings of one view, `older` taken before `newer`; null where they cannot say. */
export function rates(older: Reading | null, newer: Reading): Rates {
  if (!older) return NONE;
  const ms = newer.sampledAtMs - older.sampledAtMs;
  if (!(ms >= MIN_INTERVAL_MS) || ms > MAX_INTERVAL_MS || countersReset(older, newer)) return NONE;
  const seconds = ms / 1000;
  const drawn = newer.scoredDrawn - older.scoredDrawn;
  const judged = drawn - (newer.unclocked - older.unclocked);
  return {
    fps: drawn / seconds,
    mbps: (newer.receivedBytes - older.receivedBytes) * 8 / 1_000_000 / seconds,
    late: judged > 0 ? (newer.late - older.late) / judged : null,
    dropped: newer.dropped - older.dropped,
  };
}

/** "4K", "HD" or "SD" by the picture's height; null before a picture has been drawn. */
export function sizeLabel(height: number): string | null {
  if (!(height > 0)) return null;
  return height >= 2000 ? '4K' : height >= 720 ? 'HD' : 'SD';
}

/** The picture's exact size, "3840 × 2160"; null before a picture has been drawn. */
export function exactSize(width: number, height: number): string | null {
  return width > 0 && height > 0 ? `${width} × ${height}` : null;
}

/** The codec as people know it; null before a picture has been drawn. */
export function codecLabel(codec: Codec | null): string | null {
  return codec === 'hevc' ? 'H.265' : codec === 'avc' ? 'H.264' : null;
}

/**
 * Main or sub and why, in words. `profile` is the stream last drawn; `reason` is why the stream wanted now was chosen,
 * so the two disagree for the moment a switch takes. `fallback` is true for a stream taken because the better one
 * could not be had (the decoder could not keep up; the other stream is off, missing, or in a codec this browser cannot play).
 */
export function streamWhy(profile: Profile, reason: SelectionReason): { text: string; fallback: boolean } {
  const name = profile === 'main' ? 'Main stream' : 'Sub stream';
  const other = profile === 'main' ? 'sub' : 'main';
  switch (reason) {
    case 'decoder-pressure':
      return profile === 'sub'
        ? { text: 'Sub stream: the decoder could not keep up with main', fallback: true }
        : { text: 'Main stream, moving to sub: the decoder could not keep up', fallback: true };
    case 'line':
      return profile === 'sub'
        ? { text: 'Sub stream: the connection could not keep up with main', fallback: true }
        : { text: 'Main stream, moving to sub: the connection could not keep up', fallback: true };
    case 'codec':
      return { text: `${name}: ${other} stream not available or not playable in this browser`, fallback: true };
    case 'application':
      return { text: `${name}, as asked`, fallback: false };
    default:
      return { text: `${name}, chosen by the size drawn`, fallback: false };
  }
}

/** Whole pictures a second: "20 fps". */
export function formatFps(fps: number | null): string {
  return fps === null ? `${UNKNOWN} fps` : `${Math.round(fps)} fps`;
}

/** Megabits a second: one decimal below 10 ("6.2"), whole from 10 ("12"), "<0.1" for a trickle, "0" for none. */
export function formatMbps(mbps: number | null): string {
  if (mbps === null) return `${UNKNOWN} Mbit/s`;
  if (mbps <= 0) return '0 Mbit/s';
  const tenths = Math.round(mbps * 10) / 10;
  if (tenths < 0.1) return '<0.1 Mbit/s';
  return tenths < 10 ? `${tenths.toFixed(1)} Mbit/s` : `${Math.round(mbps)} Mbit/s`;
}

/** The whole percent shown for a late share; a share above 0 that rounds to 0 is "<1". */
export function latePercent(share: number): number {
  return Math.round(share * 100);
}

/** The late share: "2% late", "<1% late" for a few, "0% late" for none. */
export function formatLate(share: number | null): string {
  if (share === null) return `${UNKNOWN} late`;
  if (share > 0 && latePercent(share) === 0) return '<1% late';
  return `${latePercent(share)}% late`;
}

/** The number dropped over the interval: "0 dropped". */
export function formatDropped(dropped: number | null): string {
  return dropped === null ? `${UNKNOWN} dropped` : `${dropped} dropped`;
}

/** A share of time with one decimal: "0.4%", "<0.1%" for less. */
export function formatShare(share: number | null): string {
  if (share === null) return UNKNOWN;
  if (share <= 0) return '0%';
  const tenths = Math.round(share * 1000) / 10;
  return tenths < 0.1 ? '<0.1%' : `${tenths.toFixed(1)}%`;
}

/** The step of each figure as written: 1 picture a second; 0.1 Mbit/s below 10 and 1 from 10; 1 point of late share. */
export type Step = (value: number) => number;
export const fpsStep: Step = () => 1;
export const mbpsStep: Step = (value) => Math.round(value * 10) / 10 < 10 ? 0.1 : 1;
export const lateStep: Step = () => 0.01;

/** How far, in steps, a new rate may be from the figure shown before the figure is redrawn. */
export const KEEP_WITHIN_STEPS = 0.75;

/**
 * The value to show: the one last shown, while the new rate stays within three quarters of a step of the figure as
 * written (rounded to its step), so a rate sitting on a rounding boundary does not flip the text each second; else
 * the new rate. The step is the smaller of the two values' steps, so a rate crossing 10 Mbit/s is redrawn by the
 * finer one. A figure shown is therefore always less than one step from the rate over the window. A rate that is
 * exactly zero, or leaves zero, and a figure that becomes known or unknown, are shown at once.
 */
export function steady(shown: number | null, next: number | null, step: Step): number | null {
  if (shown === null || next === null || next === 0 || shown === 0) return next;
  const own = step(shown);
  const written = Math.round(shown / own) * own;
  return Math.abs(next - written) <= KEEP_WITHIN_STEPS * Math.min(own, step(next)) ? shown : next;
}

/** One view's figures as shown, and their numbers (null where unknown) for tests and totals. */
export type ViewFigures = {
  /** "4K", "HD", "SD" or "–". */
  readonly size: string;
  /** "3840 × 2160", or "–". */
  readonly exact: string;
  /** "H.265", "H.264" or "–". */
  readonly codec: string;
  readonly profile: Profile;
  readonly reason: SelectionReason;
  /** Main or sub and why, in words. */
  readonly why: string;
  readonly fallback: boolean;
  readonly fps: string;
  readonly mbps: string;
  readonly late: string;
  readonly dropped: string;
  readonly lateWarn: boolean;
  readonly droppedWarn: boolean;
  /** The rates shown, unrounded but for noise: pictures and megabits a second to 0.01, the late share to 0.0001. */
  readonly values: Rates;
};

const round2 = (value: number | null) => value === null ? null : Math.round(value * 100) / 100;

/** The figures for the newest reading, given the rates (already steadied) over the interval shown. */
export function viewFigures(newest: Reading, rated: Rates): ViewFigures {
  const why = streamWhy(newest.profile, newest.reason);
  return {
    size: sizeLabel(newest.height) ?? UNKNOWN,
    exact: exactSize(newest.width, newest.height) ?? UNKNOWN,
    codec: codecLabel(newest.codec) ?? UNKNOWN,
    profile: newest.profile,
    reason: newest.reason,
    why: why.text,
    fallback: why.fallback,
    fps: formatFps(rated.fps),
    mbps: formatMbps(rated.mbps),
    late: formatLate(rated.late),
    dropped: formatDropped(rated.dropped),
    lateWarn: rated.late !== null && latePercent(rated.late) > LATE_WARN_PERCENT,
    droppedWarn: rated.dropped !== null && rated.dropped > DROPPED_WARN,
    values: { fps: round2(rated.fps), mbps: round2(rated.mbps), late: rated.late === null ? null : Math.round(rated.late * 10_000) / 10_000, dropped: rated.dropped },
  };
}

function sameFigures(a: ViewFigures, b: ViewFigures): boolean {
  return a.size === b.size && a.exact === b.exact && a.codec === b.codec && a.profile === b.profile && a.reason === b.reason &&
    a.fps === b.fps && a.mbps === b.mbps && a.late === b.late && a.dropped === b.dropped &&
    a.lateWarn === b.lateWarn && a.droppedWarn === b.droppedWarn &&
    a.values.fps === b.values.fps && a.values.mbps === b.values.mbps && a.values.late === b.values.late && a.values.dropped === b.values.dropped;
}

/**
 * One view's readings over the last few seconds, and its figures: each reading is compared with the oldest one kept
 * (at most `WINDOW_MS` before it). A reading whose counters went back, or that is older than the last, starts again.
 * Returns the same object while nothing shown has changed, so a page redraws nothing for an unchanged figure.
 */
export class ViewReadout {
  private readings: Reading[] = [];
  private shown: Rates = NONE;
  private last?: ViewFigures;
  /** When, on the page's clock, the last fresh reading came. */
  private freshAt?: number;
  /** After stats stopped coming, readings up to this one are not used again. */
  private staleUpTo = -Infinity;

  /**
   * The figures for `reading`. With `nowMs`, the page's clock: when the view's stats have not moved on for more than
   * `STALE_MS` of it (the worker stopped sending them), the rates go back to unknown, and come back by themselves
   * from the next two fresh readings.
   */
  read(reading: Reading, nowMs?: number): ViewFigures {
    const newest = this.readings.at(-1);
    if (newest && (reading.sampledAtMs < newest.sampledAtMs || countersReset(newest, reading))) this.clear();
    // Another stream on screen (main or sub, or another picture size or codec): its rates start again, so every
    // figure shown belongs to the stream named beside it.
    if (newest && newest !== reading && (newest.profile !== reading.profile || newest.width !== reading.width ||
        newest.height !== reading.height || newest.codec !== reading.codec)) {
      this.readings = [];
      this.shown = NONE;
    }
    const latest = this.readings.at(-1);
    if (reading.sampledAtMs > this.staleUpTo && (!latest || reading.sampledAtMs > latest.sampledAtMs)) {
      this.readings.push(reading);
      this.freshAt = nowMs;
    } else if (nowMs !== undefined && this.freshAt !== undefined && nowMs - this.freshAt > STALE_MS) {
      this.readings = [];
      this.shown = NONE;
      this.freshAt = undefined;
      this.staleUpTo = reading.sampledAtMs;
    }
    while (this.readings.length > 1 && reading.sampledAtMs - this.readings[0].sampledAtMs > WINDOW_MS) this.readings.shift();
    const next = rates(this.readings.length > 1 ? this.readings[0] : null, reading);
    this.shown = {
      fps: steady(this.shown.fps, next.fps, fpsStep),
      mbps: steady(this.shown.mbps, next.mbps, mbpsStep),
      late: steady(this.shown.late, next.late, lateStep),
      dropped: next.dropped,
    };
    const figures = viewFigures(reading, this.shown);
    if (this.last && sameFigures(this.last, figures)) return this.last;
    return this.last = figures;
  }

  clear() {
    this.readings = [];
    this.shown = NONE;
    this.last = undefined;
    this.freshAt = undefined;
    this.staleUpTo = -Infinity;
  }
}

/** The page's own work: its time spent passing messages to and from the media worker, against the page's clock. */
export type WorkReading = { pageMs: number; workMs: number };

/**
 * The share of the page's time spent on that work between two readings; null where they cannot say, and null rather
 * than a share above one, which cannot be true of work done on the page's own clock.
 */
export function workShare(older: WorkReading | null, newer: WorkReading): number | null {
  if (!older) return null;
  const ms = newer.pageMs - older.pageMs;
  const work = newer.workMs - older.workMs;
  if (!(ms >= MIN_INTERVAL_MS) || ms > MAX_INTERVAL_MS || work < 0 || work > ms) return null;
  return work / ms;
}

export type Totals = { playing: number; fps: number | null; mbps: number | null };

/** The totals of the views playing: unknown while any of them is unknown, so a total is never short of a view. */
export function totals(views: readonly Pick<ViewFigures, 'values'>[]): Totals {
  let fps: number | null = 0;
  let mbps: number | null = 0;
  for (const { values } of views) {
    fps = fps === null || values.fps === null ? null : fps + values.fps;
    mbps = mbps === null || values.mbps === null ? null : mbps + values.mbps;
  }
  return { playing: views.length, fps: round2(fps), mbps: round2(mbps) };
}

/** The grid's line: "4 playing · 80 fps · 24.8 Mbit/s · page 0.3%". */
export function formatTotals(total: Totals, page: number | null): string {
  return `${total.playing} playing · ${formatFps(total.fps)} · ${formatMbps(total.mbps)} · page ${formatShare(page)}`;
}
