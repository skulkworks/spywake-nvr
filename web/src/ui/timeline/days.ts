import {
  addCalendarDays,
  formatDayLabel,
  localDateKey,
  localDateOf,
  localMidnightUs,
  type LocalDate,
  type LocalDayKey,
} from './timezone';
import { timeToX, type TimelineView } from './view';

/** Minimum visible pixel width to draw the "Loading …" text inside a hatch (from prototype timeline.js). */
export const LOADING_LABEL_MIN_WIDTH_PX = 90;

export interface LocalDaySpan {
  readonly key: LocalDayKey;
  readonly date: LocalDate;
  readonly startUs: number;
  readonly endUs: number;
  readonly durationUs: number;
}

export interface LoadingStretch {
  readonly dayKey: LocalDayKey;
  readonly startUs: number;
  readonly endUs: number;
  readonly x1: number;
  readonly x2: number;
  readonly label: string;
  readonly showLabel: boolean;
}

function localDaySpanForDate(date: LocalDate, timeZone: string): LocalDaySpan {
  const startUs = localMidnightUs(date, timeZone);
  const endUs = localMidnightUs(addCalendarDays(date, 1), timeZone);
  return {
    key: localDateKey(date),
    date,
    startUs,
    endUs,
    durationUs: endUs - startUs,
  };
}

export function localDaySpan(dayKey: LocalDayKey, timeZone: string): LocalDaySpan {
  const [year, month, day] = dayKey.split('-').map(Number);
  return localDaySpanForDate({ year, month, day }, timeZone);
}

/**
 * Returns every local calendar day in timeZone that overlaps the half-open interval [startUs, endUs).
 */
export function daysInInterval(startUs: number, endUs: number, timeZone: string): LocalDaySpan[] {
  if (endUs <= startUs) return [];
  const days: LocalDaySpan[] = [];
  let date = localDateOf(startUs, timeZone);

  while (true) {
    const span = localDaySpanForDate(date, timeZone);
    if (span.startUs >= endUs) break;
    if (span.endUs > startUs) {
      days.push(span);
    }
    date = addCalendarDays(date, 1);
  }
  return days;
}

/** "Loading today…", "Loading yesterday…" or "Loading Fri 11…": the label inside a loading hatch and on the card. */
export function formatLoadingDayLabel(timeUs: number, nowUs: number, timeZone: string): string {
  const dayLabel = formatDayLabel(timeUs, nowUs, timeZone);
  const normalized = dayLabel === 'Today' || dayLabel === 'Yesterday' ? dayLabel.toLowerCase() : dayLabel;
  return `Loading ${normalized}…`;
}

/**
 * Local days directly overlapping the visible portion of the view (up to nowUs, and at/after earliestUs).
 */
export function daysNeededForView(
  view: TimelineView,
  timeZone: string,
  nowUs: number,
  earliestUs: number | null = null,
): LocalDaySpan[] {
  const visibleEnd = Math.min(view.endUs, nowUs);
  const visibleStart = earliestUs !== null ? Math.max(view.startUs, earliestUs) : view.startUs;
  return daysInInterval(visibleStart, visibleEnd, timeZone).filter((d) => d.startUs <= nowUs);
}

function distanceToPlayhead(day: LocalDaySpan, playheadUs: number): number {
  if (playheadUs < day.startUs) return day.startUs - playheadUs;
  if (playheadUs >= day.endUs) return playheadUs - day.endUs;
  return 0;
}

/**
 * Local days to load next: days visible in the view plus any day within one view-width
 * of either visible edge ([view.startUs - spanUs, view.endUs + spanUs]), excluding days
 * that are already loaded, already pending, in the future, or completely before earliestUs.
 * Ordered with visible days first, then closest to the playhead (ties broken newer-first).
 */
export function daysToLoadNext(
  view: TimelineView,
  timeZone: string,
  nowUs: number,
  loadedDays: ReadonlySet<LocalDayKey>,
  pendingDays?: ReadonlySet<LocalDayKey>,
  earliestUs: number | null = null,
): LocalDaySpan[] {
  const prefetchStart = view.startUs - view.spanUs;
  const prefetchEnd = Math.min(view.endUs + view.spanUs, nowUs);
  const clampedStart = earliestUs !== null ? Math.max(prefetchStart, earliestUs) : prefetchStart;
  if (prefetchEnd <= clampedStart) return [];

  const candidates = daysInInterval(clampedStart, prefetchEnd, timeZone).filter((d) => {
    if (d.startUs > nowUs) return false;
    if (earliestUs !== null && d.endUs <= earliestUs) return false;
    if (loadedDays.has(d.key)) return false;
    if (pendingDays?.has(d.key)) return false;
    return true;
  });

  const isVisible = (d: LocalDaySpan): boolean =>
    d.endUs > view.startUs && d.startUs < Math.min(view.endUs, nowUs);

  return candidates.sort((a, b) => {
    const visDiff = Number(isVisible(b)) - Number(isVisible(a));
    if (visDiff !== 0) return visDiff;
    const distDiff = distanceToPlayhead(a, view.playheadUs) - distanceToPlayhead(b, view.playheadUs);
    if (distDiff !== 0) return distDiff;
    return b.startUs - a.startUs;
  });
}

/**
 * Visible stretches of the view belonging to unloaded local days, clipped to [earliestUs, nowUs].
 */
export function loadingStretches(
  view: TimelineView,
  timeZone: string,
  nowUs: number,
  loadedDays: ReadonlySet<LocalDayKey>,
  earliestUs: number | null = null,
): LoadingStretch[] {
  const needed = daysNeededForView(view, timeZone, nowUs, earliestUs);
  const stretches: LoadingStretch[] = [];

  for (const day of needed) {
    if (loadedDays.has(day.key)) continue;
    const startUs = Math.max(view.startUs, day.startUs, earliestUs ?? -Infinity);
    const endUs = Math.min(view.endUs, day.endUs, nowUs);
    if (endUs <= startUs) continue;
    const x1 = timeToX(view, startUs);
    const x2 = timeToX(view, endUs);
    stretches.push({
      dayKey: day.key,
      startUs,
      endUs,
      x1,
      x2,
      label: formatLoadingDayLabel(day.startUs, nowUs, timeZone),
      showLabel: x2 - x1 >= LOADING_LABEL_MIN_WIDTH_PX,
    });
  }

  return stretches;
}
