import { effectiveEventEndUs, isPlainMotion, type TimelineEvent } from './events';
import { addCalendarDays, localDateTimeToUtcUs, zonedParts } from './timezone';
import { HOUR_US, MIN_US, SEC_US } from './units';

export const JUMP_10S_US = 10 * SEC_US;
export const JUMP_30S_US = 30 * SEC_US;
export const JUMP_1M_US = 1 * MIN_US;
export const JUMP_1H_US = 1 * HOUR_US;

export type HoldJumpStep =
  | { readonly kind: 'offset'; readonly durationUs: number; readonly label: string }
  | { readonly kind: 'day'; readonly days: number; readonly label: string };

/** Hold-menu jump entries. */
export const HOLD_JUMP_STEPS: readonly HoldJumpStep[] = [
  { kind: 'offset', durationUs: 5 * MIN_US, label: '5 minutes' },
  { kind: 'offset', durationUs: 30 * MIN_US, label: '30 minutes' },
  { kind: 'offset', durationUs: 2 * HOUR_US, label: '2 hours' },
  { kind: 'day', days: 1, label: '1 day' },
];

/** Grace period inside an event before "previous event" jumps to the earlier event instead of restarting it (from prototype timeline.js). */
export const PREV_EVENT_RESTART_GRACE_US = 3 * SEC_US;

export interface TimeBounds {
  readonly earliestUs: number | null;
  readonly nowUs: number;
}

export interface JumpResult {
  readonly timeUs: number;
  readonly goLive: boolean;
  readonly clampedToEarliest: boolean;
  readonly targetEvent?: TimelineEvent;
}

/**
 * Holds a time inside [earliestUs, nowUs]: never later than now, and never before the oldest footage when there is
 * any. Where the two cross (now before the oldest footage), now wins. Used to keep a dragged, gliding or wheel-panned
 * playhead out of the future and before the oldest footage, as the prototype does.
 */
export function clampTimeToBounds(timeUs: number, bounds: TimeBounds): number {
  let t = Math.min(Math.round(timeUs), Math.round(bounds.nowUs));
  if (bounds.earliestUs !== null && t < Math.round(bounds.earliestUs)) {
    t = Math.min(Math.round(bounds.earliestUs), Math.round(bounds.nowUs));
  }
  return t;
}

export interface EventJumpOptions {
  readonly includeMotion?: boolean;
  /**
   * The events are several cameras', so they overlap: "previous" starts an event again only when no other has begun
   * since, or one long event would hide every shorter one begun during it.
   */
  readonly overlapping?: boolean;
  /** "Previous" comes from live, which is no place in an event: it goes to the newest start, however lately that was. */
  readonly fromLive?: boolean;
}

function clampToBounds(
  targetUs: number,
  direction: -1 | 1,
  bounds: TimeBounds,
  targetEvent?: TimelineEvent,
): JumpResult {
  const roundedTarget = Math.round(targetUs);
  const roundedNow = Math.round(bounds.nowUs);
  const roundedEarliest = bounds.earliestUs !== null ? Math.round(bounds.earliestUs) : null;

  if (direction > 0 && roundedTarget >= roundedNow) {
    return {
      timeUs: roundedNow,
      goLive: true,
      clampedToEarliest: false,
    };
  }

  let timeUs = Math.min(roundedTarget, roundedNow);
  let clampedToEarliest = false;

  if (roundedEarliest !== null && timeUs < roundedEarliest) {
    timeUs = Math.min(roundedEarliest, roundedNow);
    clampedToEarliest = true;
  }

  return targetEvent
    ? { timeUs, goLive: false, clampedToEarliest, targetEvent }
    : { timeUs, goLive: false, clampedToEarliest };
}

/**
 * Jumps backward or forward by a fixed microsecond offset (e.g. ±10s, ±30s, ±1m, ±1h),
 * clamped to [earliestUs, nowUs]. Jumping forward to or past nowUs returns goLive: true.
 */
export function jumpByOffset(
  currentUs: number,
  deltaUs: number,
  bounds: TimeBounds,
): JumpResult {
  const dir: -1 | 1 = deltaUs >= 0 ? 1 : -1;
  return clampToBounds(currentUs + deltaUs, dir, bounds);
}

/**
 * Jumps by whole local calendar days (e.g. -1 for previous day, +1 for next day) at the same
 * local wall-clock time of day in the recorder's IANA time zone (DST-safe across 23 h and 25 h days).
 * When a jump lands inside a spring-forward missing hour, it shifts forward across the gap
 * (Temporal "compatible" behaviour), and subsequent day jumps carry the shifted hour forward/back.
 */
export function jumpByDay(
  currentUs: number,
  deltaDays: number,
  timeZone: string,
  bounds: TimeBounds,
): JumpResult {
  const parts = zonedParts(currentUs, timeZone);
  const subSecondUs = currentUs - Math.floor(currentUs / SEC_US) * SEC_US;
  const targetDate = addCalendarDays(parts, deltaDays);
  const targetUs =
    localDateTimeToUtcUs(targetDate, parts.hour, parts.minute, parts.second, timeZone) +
    subSecondUs;

  const dir: -1 | 1 = deltaDays >= 0 ? 1 : -1;
  return clampToBounds(targetUs, dir, bounds);
}

/**
 * Prepares events once for jumpToPrevEvent / jumpToNextEvent: filters out plain motion
 * (unless includeMotion is true) and sorts ascending by startUs.
 */
export function prepareJumpEvents(
  events: readonly TimelineEvent[],
  options: EventJumpOptions = {},
): readonly TimelineEvent[] {
  const includeMotion = Boolean(options.includeMotion);
  return events
    .filter((e) => includeMotion || !isPlainMotion(e))
    .sort((a, b) => a.startUs - b.startUs || a.id.localeCompare(b.id));
}

/**
 * Jumps to the previous event (crossing days). Expects `sortedEvents` already ordered by
 * `startUs` ascending (for example from `prepareJumpEvents`); does not sort on every call.
 * If more than 3 s into an ongoing event, restarts that event; otherwise moves to the latest
 * event starting earlier. Returns null if there is no earlier event.
 */
export function jumpToPrevEvent(
  currentUs: number,
  sortedEvents: readonly TimelineEvent[],
  bounds: TimeBounds,
  options: EventJumpOptions = {},
): JumpResult | null {
  const includeMotion = Boolean(options.includeMotion);
  if (sortedEvents.length === 0) return null;

  // Check if playhead is currently inside an eligible event (pick the latest-starting containing event).
  let containing: TimelineEvent | null = null;
  for (const ev of options.fromLive ? [] : sortedEvents) {
    if (!includeMotion && isPlainMotion(ev)) continue;
    if (ev.startUs > currentUs) break;
    const endUs = effectiveEventEndUs(ev, bounds.nowUs);
    if (currentUs <= endUs) {
      containing = ev;
    } else if (options.overlapping && containing && ev.startUs > containing.startUs) {
      containing = null;
    }
  }

  if (containing && currentUs - containing.startUs > PREV_EVENT_RESTART_GRACE_US) {
    return clampToBounds(containing.startUs, -1, bounds, containing);
  }

  // From live an event beginning at this very moment counts too.
  const cutoffUs = containing ? containing.startUs : options.fromLive ? currentUs + 1 : currentUs;
  for (let i = sortedEvents.length - 1; i >= 0; i--) {
    const ev = sortedEvents[i];
    if (!includeMotion && isPlainMotion(ev)) continue;
    if (ev.startUs < cutoffUs) {
      return clampToBounds(ev.startUs, -1, bounds, ev);
    }
  }
  return null;
}

/**
 * Jumps to the next event (crossing days). Expects `sortedEvents` already ordered by
 * `startUs` ascending (for example from `prepareJumpEvents`); does not sort on every call.
 * Past the newest event, returns goLive: true.
 */
export function jumpToNextEvent(
  currentUs: number,
  sortedEvents: readonly TimelineEvent[],
  bounds: TimeBounds,
  options: EventJumpOptions = {},
): JumpResult {
  const includeMotion = Boolean(options.includeMotion);
  const roundedNow = Math.round(bounds.nowUs);
  if (currentUs >= roundedNow) {
    return { timeUs: roundedNow, goLive: true, clampedToEarliest: false };
  }

  for (const ev of sortedEvents) {
    if (!includeMotion && isPlainMotion(ev)) continue;
    if (ev.startUs > currentUs && ev.startUs <= roundedNow) {
      return clampToBounds(ev.startUs, 1, bounds, ev);
    }
  }

  return { timeUs: roundedNow, goLive: true, clampedToEarliest: false };
}

/**
 * `[`: jumps to the previous recording break (resumption start after a gap).
 * Expects `sortedBreakTimesUs` already sorted ascending.
 * Returns null if there is no earlier break.
 */
export function jumpToPrevRecordingBreak(
  currentUs: number,
  sortedBreakTimesUs: readonly number[],
  bounds: TimeBounds,
): JumpResult | null {
  for (let i = sortedBreakTimesUs.length - 1; i >= 0; i--) {
    if (sortedBreakTimesUs[i] < currentUs) {
      return clampToBounds(sortedBreakTimesUs[i], -1, bounds);
    }
  }
  return null;
}

/**
 * `]`: jumps to the next recording break.
 * Expects `sortedBreakTimesUs` already sorted ascending.
 * Past the newest break, returns goLive: true.
 */
export function jumpToNextRecordingBreak(
  currentUs: number,
  sortedBreakTimesUs: readonly number[],
  bounds: TimeBounds,
): JumpResult {
  const roundedNow = Math.round(bounds.nowUs);
  if (currentUs >= roundedNow) {
    return { timeUs: roundedNow, goLive: true, clampedToEarliest: false };
  }

  for (const b of sortedBreakTimesUs) {
    if (b > currentUs && b < roundedNow) {
      return clampToBounds(b, 1, bounds);
    }
  }

  return { timeUs: roundedNow, goLive: true, clampedToEarliest: false };
}
