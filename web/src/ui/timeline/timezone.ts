import { clockText, type TimeFormat } from '../time-format';
import { MS_US, SEC_US } from './units';

export interface LocalDate {
  readonly year: number;
  readonly month: number; // 1..12
  readonly day: number;   // 1..31
}

/** Local calendar day in the recorder's IANA time zone: YYYY-MM-DD. */
export type LocalDayKey = string;

export interface ZonedDateTimeParts extends LocalDate {
  readonly hour: number;   // 0..23
  readonly minute: number; // 0..59
  readonly second: number; // 0..59
  readonly weekday: string; // 'Sun'..'Sat'
  readonly monthShort: string; // 'Jan'..'Dec'
}

export interface ResolvedLocalDateTime {
  readonly utcUs: number;
  /** False when the wall-clock time falls inside a spring-forward gap. */
  readonly exists: boolean;
}

const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const;
const MONTHS_SHORT = [
  'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
  'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec',
] as const;

const DST_PROBE_MS = 3 * 3_600_000;
const MAX_MIDNIGHT_CACHE = 2048;

const formatterCache = new Map<string, Intl.DateTimeFormat>();
const midnightCache = new Map<string, number>();

function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

function pad4(n: number): string {
  return String(n).padStart(4, '0');
}

function getFormatter(timeZone: string): Intl.DateTimeFormat {
  let formatter = formatterCache.get(timeZone);
  if (!formatter) {
    formatter = new Intl.DateTimeFormat('en-US', {
      timeZone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hourCycle: 'h23',
    });
    formatterCache.set(timeZone, formatter);
  }
  return formatter;
}

function partsFromMs(utcMs: number, formatter: Intl.DateTimeFormat): ZonedDateTimeParts {
  const parts = formatter.formatToParts(new Date(utcMs));
  let year = 0;
  let month = 0;
  let day = 0;
  let hour = 0;
  let minute = 0;
  let second = 0;

  for (const part of parts) {
    if (part.type === 'year') year = Number(part.value);
    else if (part.type === 'month') month = Number(part.value);
    else if (part.type === 'day') day = Number(part.value);
    else if (part.type === 'hour') hour = Number(part.value);
    else if (part.type === 'minute') minute = Number(part.value);
    else if (part.type === 'second') second = Number(part.value);
  }
  if (hour === 24) hour = 0;

  const weekdayIndex = new Date(Date.UTC(year, month - 1, day)).getUTCDay();
  return {
    year,
    month,
    day,
    hour,
    minute,
    second,
    weekday: WEEKDAYS[weekdayIndex],
    monthShort: MONTHS_SHORT[month - 1],
  };
}

function utcOffsetMs(utcMs: number, formatter: Intl.DateTimeFormat): number {
  const wholeSecMs = Math.floor(utcMs / 1_000) * 1_000;
  const p = partsFromMs(wholeSecMs, formatter);
  const asUtcMs = Date.UTC(p.year, p.month - 1, p.day, p.hour, p.minute, p.second);
  return asUtcMs - wholeSecMs;
}

export function zonedParts(utcUs: number, timeZone: string): ZonedDateTimeParts {
  const utcMs = Math.floor(utcUs / MS_US);
  return partsFromMs(utcMs, getFormatter(timeZone));
}

export function localDateKey(date: LocalDate): LocalDayKey {
  return `${pad4(date.year)}-${pad2(date.month)}-${pad2(date.day)}`;
}

export function localDateOf(utcUs: number, timeZone: string): LocalDate {
  const p = zonedParts(utcUs, timeZone);
  return { year: p.year, month: p.month, day: p.day };
}

export function localDayKeyOf(utcUs: number, timeZone: string): LocalDayKey {
  return localDateKey(localDateOf(utcUs, timeZone));
}

export function addCalendarDays(date: LocalDate, deltaDays: number): LocalDate {
  const d = new Date(Date.UTC(date.year, date.month - 1, date.day + deltaDays));
  return {
    year: d.getUTCFullYear(),
    month: d.getUTCMonth() + 1,
    day: d.getUTCDate(),
  };
}

export function diffCalendarDays(a: LocalDate, b: LocalDate): number {
  const aMs = Date.UTC(a.year, a.month - 1, a.day);
  const bMs = Date.UTC(b.year, b.month - 1, b.day);
  return Math.round((aMs - bMs) / 86_400_000);
}

/**
 * Resolves a local wall-clock date/time in an IANA time zone to UTC microseconds.
 * - Normal times return the exact instant (`exists: true`).
 * - Fall-back overlaps return the earlier (first) occurrence (`exists: true`).
 * - Spring-forward gaps shift forward across the gap using the pre-transition offset (`exists: false`).
 */
export function resolveLocalDateTime(
  date: LocalDate,
  hour: number,
  minute: number,
  second: number,
  timeZone: string,
): ResolvedLocalDateTime {
  const formatter = getFormatter(timeZone);
  const targetAsUtcMs = Date.UTC(date.year, date.month - 1, date.day, hour, minute, second);
  const approxUtcMs = targetAsUtcMs - utcOffsetMs(targetAsUtcMs, formatter);

  const offsetBefore = utcOffsetMs(approxUtcMs - DST_PROBE_MS, formatter);
  const offsetAfter = utcOffsetMs(approxUtcMs + DST_PROBE_MS, formatter);
  const candBefore = targetAsUtcMs - offsetBefore;
  const candAfter = targetAsUtcMs - offsetAfter;

  const matches = (utcMs: number): boolean => {
    const p = partsFromMs(utcMs, formatter);
    return (
      p.year === date.year &&
      p.month === date.month &&
      p.day === date.day &&
      p.hour === hour &&
      p.minute === minute &&
      p.second === second
    );
  };

  if (matches(candBefore)) return { utcUs: candBefore * MS_US, exists: true };
  if (matches(candAfter)) return { utcUs: candAfter * MS_US, exists: true };
  return { utcUs: candBefore * MS_US, exists: false };
}

export function localDateTimeToUtcUs(
  date: LocalDate,
  hour: number,
  minute: number,
  second: number,
  timeZone: string,
): number {
  return resolveLocalDateTime(date, hour, minute, second, timeZone).utcUs;
}

export function localMidnightUs(date: LocalDate, timeZone: string): number {
  const cacheKey = `${timeZone}|${localDateKey(date)}`;
  const cached = midnightCache.get(cacheKey);
  if (cached !== undefined) return cached;
  const value = localDateTimeToUtcUs(date, 0, 0, 0, timeZone);
  if (midnightCache.size >= MAX_MIDNIGHT_CACHE) midnightCache.clear();
  midnightCache.set(cacheKey, value);
  return value;
}

/** The time of day in `timeZone`, in the server's time format unless `format` is given (`time-format.ts`). */
export function formatTime(utcUs: number, timeZone: string, includeSeconds = false, format?: TimeFormat): string {
  const p = zonedParts(utcUs, timeZone);
  return clockText(p.hour, p.minute, includeSeconds ? p.second : null, format);
}

export function formatWeekdayDate(utcUs: number, timeZone: string): string {
  const p = zonedParts(utcUs, timeZone);
  return `${p.weekday} ${p.day}`;
}

/** A day as every screen writes it: "Today", "Yesterday" or "Sun 27 Dec", always with its month, as the apps do. */
export function formatDayLabel(utcUs: number, nowUs: number, timeZone: string): string {
  const target = zonedParts(utcUs, timeZone);
  const today = zonedParts(nowUs, timeZone);
  const delta = diffCalendarDays(target, today);
  if (delta === 0) return 'Today';
  if (delta === -1) return 'Yesterday';
  return `${target.weekday} ${target.day} ${target.monthShort}`;
}

export function formatDuration(durationUs: number): string {
  const totalSec = Math.max(0, Math.round(durationUs / SEC_US));
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.floor(totalSec / 60);
  const remSec = totalSec % 60;
  if (totalMin < 60) return remSec ? `${totalMin}m ${remSec}s` : `${totalMin}m`;
  const hours = Math.floor(totalMin / 60);
  const remMin = totalMin % 60;
  return remMin ? `${hours}h ${remMin}m` : `${hours}h`;
}
