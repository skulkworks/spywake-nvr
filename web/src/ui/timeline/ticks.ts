import {
  addCalendarDays,
  formatTime,
  formatWeekdayDate,
  localDateOf,
  localMidnightUs,
  resolveLocalDateTime,
} from './timezone';
import { HOUR_US, MIN_US } from './units';
import { timeToX, type TimelineView } from './view';

/** Minimum pixel separation between adjacent ticks. */
export const MIN_TICK_GAP_PX = 64;

/** Tick step ladder: 1, 2, 5, 10, 15, 30 min, 1, 2, 3, 6 h. */
export const TICK_STEPS_US: readonly number[] = [
  1 * MIN_US,
  2 * MIN_US,
  5 * MIN_US,
  10 * MIN_US,
  15 * MIN_US,
  30 * MIN_US,
  1 * HOUR_US,
  2 * HOUR_US,
  3 * HOUR_US,
  6 * HOUR_US,
];

export interface TimelineTick {
  readonly timeUs: number;
  readonly x: number;
  readonly label: string;
  readonly isMidnight: boolean;
}

export function chooseTickStepUs(spanUs: number, widthPx: number): number {
  const safeSpan = Math.max(1, spanUs);
  const safeWidth = Math.max(1, widthPx);
  for (const step of TICK_STEPS_US) {
    if ((step / safeSpan) * safeWidth >= MIN_TICK_GAP_PX - 1e-9) {
      return step;
    }
  }
  return TICK_STEPS_US[TICK_STEPS_US.length - 1];
}

/**
 * Generates tick times, x positions, and labels for a view in the recorder's IANA time zone.
 * Handles DST spring-forward (23 h) and fall-back (25 h) days cleanly while preserving
 * exact local midnights and the 64 px minimum separation.
 */
export function timelineTicks(view: TimelineView, timeZone: string): TimelineTick[] {
  const stepUs = chooseTickStepUs(view.spanUs, view.widthPx);
  const candidates: Array<{ timeUs: number; x: number; isMidnight: boolean }> = [];

  let date = localDateOf(view.startUs, timeZone);
  for (let guard = 0; guard < 5; guard++) {
    const dayStartUs = localMidnightUs(date, timeZone);
    if (dayStartUs > view.endUs) break;
    const nextDate = addCalendarDays(date, 1);
    const nextDayStartUs = localMidnightUs(nextDate, timeZone);

    if (dayStartUs >= view.startUs && dayStartUs <= view.endUs) {
      candidates.push({
        timeUs: dayStartUs,
        x: timeToX(view, dayStartUs),
        isMidnight: true,
      });
    }

    if (stepUs <= HOUR_US) {
      // Stepping in absolute time from local midnight assumes whole-hour DST shifts
      // (known limit: 30-minute DST transitions such as Australia/Lord_Howe shift hourly ticks to :30).
      const firstK =
        dayStartUs >= view.startUs
          ? 1
          : Math.max(1, Math.ceil((view.startUs - dayStartUs) / stepUs));
      for (let t = dayStartUs + firstK * stepUs; t < nextDayStartUs && t <= view.endUs; t += stepUs) {
        candidates.push({
          timeUs: t,
          x: timeToX(view, t),
          isMidnight: false,
        });
      }
    } else {
      const stepHours = Math.round(stepUs / HOUR_US);
      for (let hour = stepHours; hour < 24; hour += stepHours) {
        const resolved = resolveLocalDateTime(date, hour, 0, 0, timeZone);
        if (!resolved.exists) continue;
        const t = resolved.utcUs;
        if (t <= dayStartUs || t >= nextDayStartUs) continue;
        if (t >= view.startUs && t <= view.endUs) {
          candidates.push({
            timeUs: t,
            x: timeToX(view, t),
            isMidnight: false,
          });
        }
      }
    }

    date = nextDate;
  }

  // Enforce minimum 64 px separation; midnight ticks always take priority over non-midnight ticks.
  const eps = 1e-6;
  const kept: Array<{ timeUs: number; x: number; isMidnight: boolean }> = [];
  for (const cand of candidates) {
    if (cand.isMidnight) {
      while (
        kept.length > 0 &&
        !kept[kept.length - 1].isMidnight &&
        cand.x - kept[kept.length - 1].x < MIN_TICK_GAP_PX - eps
      ) {
        kept.pop();
      }
      kept.push(cand);
    } else if (
      kept.length === 0 ||
      cand.x - kept[kept.length - 1].x >= MIN_TICK_GAP_PX - eps
    ) {
      kept.push(cand);
    }
  }

  return kept.map((c) => ({
    timeUs: c.timeUs,
    x: c.x,
    label: c.isMidnight
      ? formatWeekdayDate(c.timeUs, timeZone)
      : formatTime(c.timeUs, timeZone, false),
    isMidnight: c.isMidnight,
  }));
}
