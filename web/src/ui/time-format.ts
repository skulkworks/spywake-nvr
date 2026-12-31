// How a time of day is written: one setting on the server for
// every client, 24-hour unless an admin chose 12-hour (`time_format` in Viewing). Every time of day the page shows goes
// through `clockText`, most of them by `formatTime` (timeline/timezone.ts), which adds the server's time zone. The one
// exception is text drawn on a camera's picture, which has a pattern of its own (Viewing's `time_pattern`).
//
// The setting is Svelte state in plain TypeScript: a component, `$derived` or `$effect` that formats a time follows a
// change of it at once. Code that keeps formatted text outside those (the event lists' rows) listens with
// `onTimeFormat` and formats with `untrackedTimeFormat`.
import { untrack } from 'svelte';
import { SvelteMap } from 'svelte/reactivity';
import type { Viewing } from '../lib/sw/api';

export type TimeFormat = NonNullable<Viewing['time_format']>;

export const DEFAULT_TIME_FORMAT: TimeFormat = '24h';

// Marked pure so the media worker, which shares timezone.ts but formats no time of day, leaves it out.
const state = /* @__PURE__ */ new SvelteMap<'format', TimeFormat>([['format', DEFAULT_TIME_FORMAT]]);
const listeners = /* @__PURE__ */ new Set<() => void>();

/** The format now; read in a component, `$derived` or `$effect`, it is followed. */
export const timeFormat = (): TimeFormat => state.get('format') ?? DEFAULT_TIME_FORMAT;

/** The format now, for code that listens with `onTimeFormat` instead. */
export const untrackedTimeFormat = (): TimeFormat => untrack(timeFormat);

/** Takes the server's setting; none (an older server, no one signed in) or one this client doesn't know is 24-hour. */
export function setTimeFormat(setting: string | null | undefined): void {
  const next = setting === '12h' ? '12h' : DEFAULT_TIME_FORMAT;
  if (next === untrackedTimeFormat()) return;
  state.set('format', next);
  for (const listener of [...listeners]) listener();
}

/** Calls `listener` after each change of the format, until the function returned is called. */
export function onTimeFormat(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

const two = (n: number) => String(n).padStart(2, '0');

/** A time of day: "15:04" or "3:04 PM", with ":05" after the minutes when seconds are given. Its space never wraps. */
export function clockText(hour: number, minute: number, second: number | null = null, format = timeFormat()): string {
  const rest = `:${two(minute)}${second === null ? '' : `:${two(second)}`}`;
  return format === '12h' ? `${hour % 12 || 12}${rest}\u00a0${hour < 12 ? 'AM' : 'PM'}` : `${two(hour)}${rest}`;
}

const MINUTES_IN_DAY = 1_440;

/** Minutes after midnight as a time of day; midnight at the end of a day is midnight. */
export function minuteText(minute: number): string {
  const m = minute % MINUTES_IN_DAY;
  return clockText(Math.floor(m / 60), m % 60);
}

/**
 * Minutes after midnight from a time typed either way, whichever is set: "22:30", "2230", "22", "10:30 pm", "10pm",
 * "10 p.m.". Without a separator minutes need all four digits: "123" could be two times. Null when it isn't a time.
 */
export function parseMinute(text: string): number | null {
  const match = /^(?:(\d{1,2})(?:[:.](\d{2}))?|(\d{2})(\d{2}))\s*(?:([ap])(?:m|\.m\.)?)?$/i.exec(text.trim());
  if (!match) return null;
  let hour = Number(match[1] ?? match[3]);
  const minute = Number(match[2] ?? match[4] ?? 0);
  const half = match[5]?.toLowerCase();
  if (half) {
    if (hour < 1 || hour > 12) return null;
    hour = hour % 12 + (half === 'p' ? 12 : 0);
  }
  return hour < 24 && minute < 60 ? hour * 60 + minute : null;
}
